//! The CalDAV `calendar-query` REPORT (plan dav-3, Task 8, Q1-Q11; DAV spec 14.2, 14.3; RFC 4791 7.8, 9.6, 9.7, 9.9;
//! plan rulings 12, 13, 15, 19, P6, P7, P10; S1, S3, S12, S16, S32). Each `.ics` input is a file in
//! `crates/ferrobase-pkg-dav/tests/fixtures/ical/`.
//!
//! Test rules: no sleep, no poll, no time bound. No password and no `Authorization` header goes into a failure message:
//! each assert names a status, a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient, hide_titled};
use ferrobase_pkg_dav::object::etag::etag_of;
use quick_xml::events::Event;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The bytes of the fixture `dir/name`.
fn fixture(dir: &str, name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-dav/tests/fixtures/ical").join(dir).join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of the calendar `calendar` in the home of `user`.
fn calendar(user: &str, calendar: &str) -> String {
    format!("/dav/cal/{user}/calendar/{calendar}/")
}

/// The path of the object `name` of `calendar` in the home of `user`.
fn object(user: &str, calendar: &str, name: &str) -> String {
    format!("/dav/cal/{user}/calendar/{calendar}/{name}")
}

fn put(client: &DavClient, path: &str, body: &[u8]) {
    let answer = client.send("PUT", path, &[("Content-Type", "text/calendar; charset=utf-8")], body);
    assert_eq!(answer.status, 201, "PUT {path}: {}", shown(&answer));
}

/// A `calendar-query` of `path` with `Depth: 1`, the inner XML `prop` of `D:prop` and `filter` of `C:filter`.
fn query(client: &DavClient, path: &str, prop: &str, filter: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop>{prop}</D:prop><C:filter>{filter}</C:filter></C:calendar-query>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "1")], body.as_bytes())
}

/// A filter of the component `component` in a time range from `start` to `end` (`YYYYMMDDTHHMMSSZ`).
fn in_range(component: &str, start: &str, end: &str) -> String {
    format!(
        r#"<C:comp-filter name="VCALENDAR"><C:comp-filter name="{component}"><C:time-range start="{start}" end="{end}"/></C:comp-filter></C:comp-filter>"#
    )
}

/// The responses of a 207: each href with its `getetag` and its `calendar-data`, read by an XML reader (which changes a
/// CRLF of the text to LF, as each client's reader does).
fn responses(answer: &DavAnswer) -> BTreeMap<String, (Option<String>, Option<String>)> {
    assert_eq!(answer.status, 207, "{}", shown(answer));
    let xml = answer.xml();
    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut out = BTreeMap::new();
    let (mut href, mut etag, mut data) = (String::new(), None::<String>, None::<String>);
    let mut open: Option<String> = None;
    loop {
        let event = reader.read_event().unwrap_or_else(|e| panic!("the answer is not XML: {e}\n{xml}"));
        match event {
            Event::Start(start) => {
                let name = start.local_name().as_ref().to_string();
                if ["href", "getetag", "calendar-data"].contains(&name.as_str()) {
                    open = Some(name);
                }
            }
            Event::End(end) => {
                let name = end.local_name().as_ref().to_string();
                if name == "response" {
                    out.insert(std::mem::take(&mut href), (etag.take(), data.take()));
                }
                open = None;
            }
            Event::Text(text) => push_text(open.as_deref(), &text.xml10_content(), &mut href, &mut etag, &mut data),
            Event::GeneralRef(reference) => {
                let text = match reference.resolve_char_ref().unwrap_or_else(|e| panic!("a bad reference: {e}")) {
                    Some(character) => character.to_string(),
                    None => match &*reference {
                        "lt" => "<".to_string(),
                        "gt" => ">".to_string(),
                        "amp" => "&".to_string(),
                        "apos" => "'".to_string(),
                        "quot" => "\"".to_string(),
                        other => panic!("an unknown entity {other}"),
                    },
                };
                push_text(open.as_deref(), &text, &mut href, &mut etag, &mut data);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

fn push_text(open: Option<&str>, text: &str, href: &mut String, etag: &mut Option<String>, data: &mut Option<String>) {
    match open {
        Some("href") => href.push_str(text),
        Some("getetag") => etag.get_or_insert_with(String::new).push_str(text),
        Some("calendar-data") => data.get_or_insert_with(String::new).push_str(text),
        _ => {}
    }
}

/// The hrefs of the responses of a 207, as a set.
fn hrefs(answer: &DavAnswer) -> BTreeSet<String> {
    responses(answer).into_keys().collect()
}

/// The set of the paths `names` of `calendar` in the home of `user`.
fn set(user: &str, calendar: &str, names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| object(user, calendar, name)).collect()
}

/// The content lines of a text, unfolded.
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).filter(|line| !line.is_empty()) {
        match (line.strip_prefix(' '), out.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// The lines `DTSTART`, `RECURRENCE-ID` and `STATUS` of each VEVENT of a text, one string for each VEVENT.
fn instances(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut current: Option<Vec<String>> = None;
    for line in lines(text) {
        match line.as_str() {
            "BEGIN:VEVENT" => current = Some(Vec::new()),
            "END:VEVENT" => out.extend(current.take().map(|parts| parts.join(" "))),
            _ => {
                if let Some(parts) = current.as_mut()
                    && ["DTSTART", "RECURRENCE-ID", "STATUS"].iter().any(|name| line.starts_with(name))
                {
                    parts.push(line);
                }
            }
        }
    }
    out
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// The event of the calendar `calendar` whose `dav_name` is `name`, as `user` reads it.
fn event_named(dav: &DavApp, user: &str, calendar: &str, name: &str) -> Value {
    let rows = dav.sync_rows(user, "calendar/events");
    rows.into_iter().find(|row| row["calendar"] == calendar && row["dav_name"] == name).unwrap_or_else(|| panic!("no event {name}"))
}

/// Q1 (spec 14.3; ruling 12): a week of `Work` gives the series for the week of one of its instances, and nothing for the
/// week of its EXDATE; the all-day event and the task are not in either week.
#[test]
fn a_time_range_returns_the_overlapping_events() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = calendar(ann, &seeded.work);
    let week = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260126T000000Z", "20260202T000000Z"));
    assert_eq!(hrefs(&week), set(ann, &seeded.work, &["work-series.ics"]), "{}", shown(&week));
    let exdate = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260202T000000Z", "20260209T000000Z"));
    assert!(hrefs(&exdate).is_empty(), "the week of the EXDATE: {}", shown(&exdate));
    let may = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260501T000000Z", "20260502T000000Z"));
    assert_eq!(hrefs(&may), set(ann, &seeded.work, &["work-allday.ics"]), "{}", shown(&may));
}

/// Q2 (RFC 4791 9.7.5): a `text-match` on SUMMARY, with the default collation; the twin with a text that no event has.
#[test]
fn text_match_on_summary() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = calendar(ann, &seeded.work);
    let summary = |text: &str| {
        format!(
            r#"<C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY"><C:text-match>{text}</C:text-match></C:prop-filter></C:comp-filter></C:comp-filter>"#
        )
    };
    let found = query(&client, &path, "<D:getetag/>", &summary("TEAM"));
    assert_eq!(hrefs(&found), set(ann, &seeded.work, &["work-series.ics"]), "{}", shown(&found));
    let labour = query(&client, &path, "<D:getetag/>", &summary("labour"));
    assert_eq!(hrefs(&labour), set(ann, &seeded.work, &["work-allday.ics"]), "{}", shown(&labour));
    let none = query(&client, &path, "<D:getetag/>", &summary("Holiday"));
    assert!(hrefs(&none).is_empty(), "{}", shown(&none));
}

/// Q3 (Review Focus 1): the Berlin series for two weeks of each DST change, with `expand`: each instance at 09:00 local
/// (08:00 or 07:00 UTC), the moved instance at its new time and not at its old one; with `limit-recurrence-set`, the
/// master and the cancelled override (STATUS:CANCELLED) of its week.
#[test]
fn the_dst_week_with_expand() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let (path, series) = (calendar(ann, &seeded.work), object(ann, &seeded.work, "work-series.ics"));
    let expanded = |start: &str, end: &str| {
        let prop = format!(r#"<D:getetag/><C:calendar-data><C:expand start="{start}" end="{end}"/></C:calendar-data>"#);
        let answer = query(&client, &path, &prop, &in_range("VEVENT", start, end));
        let all = responses(&answer);
        let data = all.get(&series).and_then(|(_, data)| data.clone()).unwrap_or_else(|| panic!("no series: {}", shown(&answer)));
        assert!(!data.contains("VTIMEZONE") && !data.contains("RRULE"), "{data}");
        instances(&data)
    };
    let march: BTreeSet<String> =
        ["DTSTART:20260324T080000Z RECURRENCE-ID:20260324T080000Z", "RECURRENCE-ID:20260331T070000Z DTSTART:20260331T090000Z"]
            .map(str::to_string)
            .into();
    assert_eq!(expanded("20260323T000000Z", "20260406T000000Z"), march, "March");
    let october: BTreeSet<String> =
        ["DTSTART:20261020T070000Z RECURRENCE-ID:20261020T070000Z", "DTSTART:20261027T080000Z RECURRENCE-ID:20261027T080000Z"]
            .map(str::to_string)
            .into();
    assert_eq!(expanded("20261019T000000Z", "20261102T000000Z"), october, "October");

    let prop = r#"<C:calendar-data><C:limit-recurrence-set start="20260406T000000Z" end="20260413T000000Z"/></C:calendar-data>"#;
    let answer = query(&client, &path, prop, &in_range("VEVENT", "20260406T000000Z", "20260413T000000Z"));
    let data = responses(&answer).get(&series).and_then(|(_, data)| data.clone()).unwrap_or_else(|| panic!("{}", shown(&answer)));
    let want: BTreeSet<String> = [
        "DTSTART;TZID=Europe/Berlin:20260106T090000",
        "RECURRENCE-ID;TZID=Europe/Berlin:20260407T090000 DTSTART;TZID=Europe/Berlin:20260407T090000 STATUS:CANCELLED",
    ]
    .map(str::to_string)
    .into();
    assert_eq!(instances(&data), want, "the master and the cancelled override: {data}");
}

/// Q4 (spec 16.3; ruling 12): a web change of the start of the New York series (with its end, and `recurrence_end` left
/// old) moves it into a range that its stored text does not hold. The query tests the merged text (`object_text`).
#[test]
fn a_web_edit_is_seen_by_the_query() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = calendar(ann, &seeded.home);
    let range = in_range("VEVENT", "20260413T000000Z", "20260414T000000Z");
    let before = query(&client, &path, "<D:getetag/>", &range);
    assert!(hrefs(&before).is_empty(), "the series ends on 2026-03-23: {}", shown(&before));
    let four_weeks = 28 * 86_400_000_i64;
    let row = event_named(&dav, ann, &seeded.home, "home-dst-series.ics");
    let (start, end) = (row["start"].as_i64().unwrap_or_default(), row["ends"].as_i64().unwrap_or_default());
    let set_values = json!({ "start": start + four_weeks, "ends": end + four_weeks });
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": seeded.dst_series, "set": set_values }]));
    let after_row = event_named(&dav, ann, &seeded.home, "home-dst-series.ics");
    assert!(row["recurrence_end"].as_i64().is_some(), "{row}");
    assert_eq!(after_row["recurrence_end"], row["recurrence_end"], "recurrence_end is left old");
    let after = query(&client, &path, "<D:getetag/>", &range);
    assert_eq!(hrefs(&after), set(ann, &seeded.home, &["home-dst-series.ics"]), "{}", shown(&after));
}

/// Q5 (ruling 13): with `maxExpandInstances` 5, a range with 10 instances of the series is 507
/// `number-of-matches-within-limits`; the twin, a range of 5 instances, is 207. The cap counts the instances of all
/// objects of one REPORT: one more event in the range of 5 makes it 507.
#[test]
fn the_cap_is_507() {
    let dav = DavApp::start_with(&["pkg.dav.maxExpandInstances=5"]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = calendar(ann, &seeded.work);
    let five = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260105T000000Z", "20260212T000000Z"));
    assert_eq!(hrefs(&five), set(ann, &seeded.work, &["work-series.ics"]), "{}", shown(&five));
    let ten = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260105T000000Z", "20260318T000000Z"));
    assert_eq!(ten.status, 507, "{}", shown(&ten));
    assert!(ten.xml().contains("number-of-matches-within-limits"), "{}", shown(&ten));
    put(&client, &object(ann, &seeded.work, "one-more.ics"), &fixture("query", "q05-one-more.ics"));
    let six = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260105T000000Z", "20260212T000000Z"));
    assert_eq!(six.status, 507, "{}", shown(&six));
}

/// Q6 (S1, S2, S3): Bob, a reader of Ann's `Home`, queries it at his own path and gets its event (and not the event of
/// his own calendar); a query of `Work` at Ann's path, or at his own path, is 404 with the body of a missing path. The
/// twin: Ann's query of `Work` gives its series.
#[test]
fn a_shared_calendar_query_reads_through_the_rules() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let all = r#"<C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"/></C:comp-filter>"#;
    let home = query(&bob_client, &calendar(bob, &seeded.home), "<D:getetag/>", all);
    assert_eq!(hrefs(&home), set(bob, &seeded.home, &["home-dst-series.ics"]), "{}", shown(&home));
    let missing = query(&bob_client, &calendar(bob, "none"), "<D:getetag/>", all);
    assert_eq!(missing.status, 404, "{}", shown(&missing));
    for path in [calendar(ann, &seeded.work), calendar(bob, &seeded.work), calendar(ann, &seeded.home)] {
        let answer = query(&bob_client, &path, "<D:getetag/>", all);
        assert_eq!((answer.status, answer.body.clone()), (404, missing.body.clone()), "{path}: {}", shown(&answer));
    }
    let twin = query(&ann_client, &calendar(ann, &seeded.work), "<D:getetag/>", all);
    assert_eq!(hrefs(&twin), set(ann, &seeded.work, &["work-series.ics", "work-allday.ics"]), "{}", shown(&twin));
}

/// Q6b (S1): the rows of a calendar that the user can read are read with the user's authority. A row that the read rule
/// hides (the title `Hidden`) is not in the answer; the twin, a row with another title, is.
#[test]
fn a_row_that_the_rules_hide_is_left_out() {
    let dav = DavApp::start_edited(hide_titled, &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "hidden.ics"), &fixture("query", "q06-hidden.ics"));
    put(&client, &object(ann, &seeded.work, "shown.ics"), &fixture("query", "q06-shown.ics"));
    let answer = query(&client, &calendar(ann, &seeded.work), "<D:getetag/>", &in_range("VEVENT", "20260716T000000Z", "20260717T000000Z"));
    assert_eq!(hrefs(&answer), set(ann, &seeded.work, &["shown.ics"]), "{}", shown(&answer));
    assert!(!answer.xml().contains("Hidden") && !answer.xml().contains("q06-hidden"), "{}", shown(&answer));
}

/// Q12 (ruling 13; alarm reach ruling): Ann writes a daily event whose alarm is 5000 weeks before each instance into
/// `Home`, which Bob can read. Bob's VALARM range query is 207, not 507: an alarm that reaches more than 366 days does not
/// match, the window does not grow, and one `warn` line `dav_alarm_reach_capped` names the row. The twin: a VEVENT range
/// query still gives the event.
#[test]
fn a_far_alarm_does_not_stop_the_queries_of_others() {
    let (dav, log) = DavApp::start_logged(|_| {});
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    put(&ann_client, &object(ann, &seeded.home, "far.ics"), &fixture("query", "q12-far-alarm.ics"));
    let path = calendar(bob, &seeded.home);
    let alarms = r#"<C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:comp-filter name="VALARM"><C:time-range start="20260713T000000Z" end="20260720T000000Z"/></C:comp-filter></C:comp-filter></C:comp-filter>"#;
    let answer = query(&bob_client, &path, "<D:getetag/>", alarms);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(!hrefs(&answer).contains(&object(bob, &seeded.home, "far.ics")), "{}", shown(&answer));
    let twin = query(&bob_client, &path, "<D:getetag/>", &in_range("VEVENT", "20260713T000000Z", "20260714T000000Z"));
    assert!(hrefs(&twin).contains(&object(bob, &seeded.home, "far.ics")), "{}", shown(&twin));
    let id = event_named(&dav, ann, &seeded.home, "far.ics")["id"].as_str().unwrap_or_default().to_string();
    let lines = log.stop(dav);
    let capped: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_alarm_reach_capped").collect();
    assert_eq!(capped.len(), 1, "{capped:?}");
    assert_eq!(capped[0]["fields"]["row"], json!(id), "{}", capped[0]);
}

/// Q1b (ruling 13; Task 4): the zones are found for each text. Two texts with no VTIMEZONE that name different zones
/// (Europe/Berlin, America/New_York) are both in the answer of one range.
#[test]
fn texts_with_named_zones_and_no_vtimezone() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "berlin.ics"), &fixture("query", "q01-berlin-no-zone.ics"));
    put(&client, &object(ann, &seeded.work, "new-york.ics"), &fixture("query", "q01-new-york-no-zone.ics"));
    let answer = query(&client, &calendar(ann, &seeded.work), "<D:getetag/>", &in_range("VEVENT", "20260720T000000Z", "20260721T000000Z"));
    assert_eq!(hrefs(&answer), set(ann, &seeded.work, &["berlin.ics", "new-york.ics"]), "{}", shown(&answer));
}

/// Q7 (P10; ruling 19; RFC 4791 9.9): a VTODO with no DTSTART, DUE, COMPLETED or CREATED (its columns `start` and `end`
/// are 0) matches each range; the seeded task, due on 2026-05-15, does not match a range in 2030.
#[test]
fn vtodo_without_dates_matches_each_range() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "plants.ics"), &fixture("query", "q07-todo-no-dates.ics"));
    let row = event_named(&dav, ann, &seeded.work, "plants.ics");
    assert_eq!((row["start"].clone(), row["ends"].clone()), (json!(0), json!(0)), "{row}");
    let path = calendar(ann, &seeded.work);
    for (start, end) in [("20300101T000000Z", "20300102T000000Z"), ("19990101T000000Z", "19990102T000000Z")] {
        let answer = query(&client, &path, "<D:getetag/>", &in_range("VTODO", start, end));
        assert_eq!(hrefs(&answer), set(ann, &seeded.work, &["plants.ics"]), "{start}: {}", shown(&answer));
    }
    let may = query(&client, &path, "<D:getetag/>", &in_range("VTODO", "20260515T000000Z", "20260516T000000Z"));
    assert_eq!(hrefs(&may), set(ann, &seeded.work, &["plants.ics", "work-todo.ics"]), "{}", shown(&may));
}

/// A text of `index` of about 10 MB (below `maxObjectBytes`): seven of them are more than one page of a read (64 MiB).
/// The text is a fixture head with padding lines; a 10 MiB file in the repository would add 10 MiB to each clone.
fn large_text(index: usize) -> Vec<u8> {
    let head = String::from_utf8(fixture("query", "q08-large-head.ics")).unwrap_or_default();
    let mut text = head.replace("\r\n", "\n").replace('\n', "\r\n").replace("INDEX", &index.to_string());
    // Long lines: a text has at most 100,000 properties (ruling P8).
    let pad = format!("X-PAD:{}\r\n", "a".repeat(4_000));
    for _ in 0..2_500 {
        text.push_str(&pad);
    }
    text.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    text.into_bytes()
}

/// Q8 (Review Focus 6; P7; S16): seven objects of about 10 MB each (70 MB, more than one page of 64 MiB) in `Home`: a
/// query of their day that asks for `getetag` only gives each of the seven with its ETag, so the read went on after the
/// byte stop of the first page. The bound of one page is held by Task 0 (Y1); a row alone above `PAGE_BYTES` by Y2.
#[test]
fn a_page_is_bounded_by_bytes() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let mut want = BTreeMap::new();
    for index in 0..7 {
        let path = object(ann, &seeded.home, &format!("large-{index}.ics"));
        let text = large_text(index);
        assert!(text.len() > 10_000_000 && text.len() <= 10_485_760, "{}", text.len());
        put(&client, &path, &text);
        want.insert(path, (Some(etag_of(&text)), None));
    }
    let answer = query(&client, &calendar(ann, &seeded.home), "<D:getetag/>", &in_range("VEVENT", "20260715T000000Z", "20260716T000000Z"));
    assert_eq!(responses(&answer), want);
}

/// Q9 (D12; ruling 19): a zero-length event at the range start is in the answer: a DTEND equal to DTSTART, and an RDATE
/// series whose last instance (its `recurrenceEnd`) is at the range start. The twin range that ends at that time has
/// neither.
#[test]
fn zero_length_event_at_the_range_start() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "zero.ics"), &fixture("query", "q09-zero-length.ics"));
    put(&client, &object(ann, &seeded.work, "rdate.ics"), &fixture("query", "q09-rdate.ics"));
    let path = calendar(ann, &seeded.work);
    let at = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260801T100000Z", "20260801T110000Z"));
    assert_eq!(hrefs(&at), set(ann, &seeded.work, &["zero.ics", "rdate.ics"]), "{}", shown(&at));
    let before = query(&client, &path, "<D:getetag/>", &in_range("VEVENT", "20260801T090000Z", "20260801T100000Z"));
    assert!(hrefs(&before).is_empty(), "{}", shown(&before));
}

/// Q10 (S32): a stored text that no longer parses (the web app wrote it) is left out of the answer, with one `warn` line
/// that names the row id and no text; the other objects of the range are in the answer (207, not 500). The twin: before
/// the web write, the object is in the answer.
#[test]
fn a_bad_stored_text_is_left_out() {
    let (dav, log) = DavApp::start_logged(|_| {});
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "new.ics"), &fixture("put", "u01-new.ics"));
    let path = calendar(ann, &seeded.work);
    let range = in_range("VEVENT", "20260713T000000Z", "20260720T000000Z");
    let before = query(&client, &path, "<D:getetag/>", &range);
    assert_eq!(hrefs(&before), set(ann, &seeded.work, &["work-series.ics", "new.ics"]), "{}", shown(&before));
    let id = event_named(&dav, ann, &seeded.work, "new.ics")["id"].as_str().unwrap_or_default().to_string();
    let bad = String::from_utf8(fixture("query", "q10-unreadable.ics")).unwrap_or_default();
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": id, "set": { "ics": bad } }]));
    let after = query(&client, &path, "<D:getetag/>", &range);
    assert_eq!(hrefs(&after), set(ann, &seeded.work, &["work-series.ics"]), "{}", shown(&after));
    let lines = log.stop(dav);
    let unreadable: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_text_unreadable").collect();
    assert_eq!(unreadable.len(), 1, "{unreadable:?}");
    assert_eq!(unreadable[0]["fields"]["row"], json!(id), "{}", unreadable[0]);
    assert!(!unreadable[0].to_string().contains("A text that the web app cut"), "{}", unreadable[0]);
}

/// Q10b (S32): a stored text that parses but names a zone that no table has (the web app wrote it) is left out of the
/// answer, with one `warn` line `dav_text_unexpandable` that names the row id, and no `dav_text_unreadable` line. The
/// twin: before the web write, the object is in the answer.
#[test]
fn a_stored_text_with_an_unknown_zone_is_left_out() {
    let (dav, log) = DavApp::start_logged(|_| {});
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "new.ics"), &fixture("put", "u01-new.ics"));
    let path = calendar(ann, &seeded.work);
    let range = in_range("VEVENT", "20260713T000000Z", "20260720T000000Z");
    let before = query(&client, &path, "<D:getetag/>", &range);
    assert_eq!(hrefs(&before), set(ann, &seeded.work, &["work-series.ics", "new.ics"]), "{}", shown(&before));
    let id = event_named(&dav, ann, &seeded.work, "new.ics")["id"].as_str().unwrap_or_default().to_string();
    let zone = String::from_utf8(fixture("query", "q10-unknown-zone.ics")).unwrap_or_default();
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": id, "set": { "ics": zone } }]));
    let after = query(&client, &path, "<D:getetag/>", &range);
    assert_eq!(hrefs(&after), set(ann, &seeded.work, &["work-series.ics"]), "{}", shown(&after));
    let lines = log.stop(dav);
    let named = |event: &str| -> Vec<Value> { lines.iter().filter(|line| line["fields"]["event"] == event).cloned().collect() };
    let unexpandable = named("dav_text_unexpandable");
    assert_eq!(unexpandable.len(), 1, "{unexpandable:?}");
    assert_eq!(unexpandable[0]["fields"]["row"], json!(id), "{}", unexpandable[0]);
    assert!(named("dav_text_unreadable").is_empty(), "the text parses");
}

/// Q11 (S12): the `calendar-data` of the seeded series, read by an XML reader, is the bytes of its GET, CRLF included:
/// each CR of the text is written as `&#13;`.
#[test]
fn calendar_data_keeps_cr() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let series = object(ann, &seeded.work, "work-series.ics");
    let get = client.send("GET", &series, &[], b"");
    assert_eq!(get.status, 200, "{}", shown(&get));
    assert!(get.body.windows(2).any(|pair| pair == b"\r\n"), "the stored text has CRLF");
    let answer = query(
        &client,
        &calendar(ann, &seeded.work),
        "<D:getetag/><C:calendar-data/>",
        &in_range("VEVENT", "20260126T000000Z", "20260202T000000Z"),
    );
    assert!(answer.xml().contains("&#13;"), "{}", shown(&answer));
    let found = responses(&answer);
    let (etag, data) = found.get(&series).cloned().unwrap_or_else(|| panic!("no series: {}", shown(&answer)));
    assert_eq!(data.map(String::into_bytes), Some(get.body.clone()), "the calendar-data is the GET text");
    assert_eq!(etag.as_deref(), get.header("etag"), "the ETag is the GET ETag");
}
