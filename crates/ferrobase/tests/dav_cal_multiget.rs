//! The CalDAV `calendar-multiget` REPORT (plan dav-3, Task 9, H1-H3, H7, H10; DAV spec 14.2; RFC 4791 7.9; plan rulings
//! 15, P6, P7; S1, S3, S6, S16). Each `.ics` input is a file in `crates/ferrobase-pkg-dav/tests/fixtures/ical/`.
//!
//! Test rules: no sleep, no poll, no time bound. No password and no `Authorization` header goes into a failure message:
//! each assert names a status, a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeMap;
use std::path::Path;

use dav_support::report::{instances, response_blocks, responses, responses_with_status};
use dav_support::{DavAnswer, DavApp, DavClient, hide_titled};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const OK: &str = "HTTP/1.1 200 OK";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found";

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

/// A `calendar-multiget` of `path` with the inner XML `prop` of `D:prop` and the hrefs `hrefs`.
fn multiget(client: &DavClient, path: &str, prop: &str, hrefs: &[String]) -> DavAnswer {
    let hrefs: String = hrefs.iter().map(|href| format!("<D:href>{href}</D:href>")).collect();
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop>{prop}</D:prop>{hrefs}</C:calendar-multiget>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "1")], body.as_bytes())
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// The id of the event of the calendar `calendar` whose `dav_name` is `name`, as `user` reads it.
fn event_id(dav: &DavApp, user: &str, calendar: &str, name: &str) -> String {
    let rows = dav.sync_rows(user, "calendar/events");
    let row =
        rows.into_iter().find(|row| row["calendar"] == calendar && row["dav_name"] == name).unwrap_or_else(|| panic!("no event {name}"));
    row["id"].as_str().unwrap_or_default().to_string()
}

/// The 404 responses of `answer` with their hrefs replaced by `HREF`: the same bytes for each kind of missing object (S3).
fn not_found_blocks(answer: &DavAnswer, hrefs: &[String]) -> Vec<String> {
    let blocks = response_blocks(answer);
    hrefs
        .iter()
        .map(|href| {
            let tag = format!("<D:href>{href}</D:href>");
            let block =
                blocks.iter().find(|block| block.contains(&tag)).unwrap_or_else(|| panic!("no response of {href}: {}", shown(answer)));
            block.replace(&tag, "<D:href>HREF</D:href>")
        })
        .collect()
}

/// H1 (spec 14.2; RFC 4791 7.9): a multiget of the three objects of `Work` gives each with the `calendar-data` and the
/// ETag of its GET; a web-made row (no `href`) is found at `<row id>.ics`.
#[test]
fn multiget_returns_each_href() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let row = json!({
        "id": test_id("h1-web"), "calendar": seeded.work, "ical_uid": "h1-web@example.test", "kind": "VEVENT",
        "title": "Web", "start": 1_784_116_800_000_i64, "ends": 1_784_120_400_000_i64, "all_day": false,
    });
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "calendar/events", "row": row }]));
    let web_name = format!("{}.ics", test_id("h1-web"));
    let names = ["work-series.ics", "work-allday.ics", "work-todo.ics", web_name.as_str()];
    let hrefs: Vec<String> = names.iter().map(|name| object(ann, &seeded.work, name)).collect();
    let answer = multiget(&client, &calendar(ann, &seeded.work), "<D:getetag/><C:calendar-data/>", &hrefs);
    let mut want = BTreeMap::new();
    for href in &hrefs {
        let get = client.send("GET", href, &[], b"");
        assert_eq!(get.status, 200, "GET {href}: {}", shown(&get));
        // The CR of the text is `&#13;` in the answer (S12): the reader gives the GET bytes.
        let text = String::from_utf8(get.body.clone()).unwrap_or_default();
        want.insert(href.clone(), (get.header("etag").map(str::to_string), Some(text)));
    }
    assert_eq!(responses(&answer), want, "{}", shown(&answer));
}

/// H2 (Review Focus 3; S1, S3, S6): Bob, a reader of Ann's `Home`, sends a multiget on `Home` at his path that names its
/// event and the series of `Work` (at his path and at Ann's path): 200 with the data of the first, 404 with no data for
/// the others. Both hidden hrefs are outside the calendar of the request, so the scope check alone makes them 404; H2b
/// tests the read rules on hrefs inside the calendar.
#[test]
fn multiget_hides_what_the_user_cannot_read() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let client = dav.client(BOB);
    let shown_href = object(bob, &seeded.home, "home-dst-series.ics");
    let hidden = [object(bob, &seeded.work, "work-series.ics"), object(ann, &seeded.work, "work-series.ics")];
    let mut hrefs = vec![shown_href.clone()];
    hrefs.extend(hidden.iter().cloned());
    let answer = multiget(&client, &calendar(bob, &seeded.home), "<D:getetag/><C:calendar-data/>", &hrefs);
    let found = responses_with_status(&answer);
    assert_eq!(found.len(), 3, "{}", shown(&answer));
    let (status, etag, data) = found.get(&shown_href).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert_eq!(status, OK, "{}", shown(&answer));
    assert!(etag.is_some() && data.is_some_and(|data| data.contains("home-dst-series@example.test")), "{}", shown(&answer));
    for href in &hidden {
        assert_eq!(found.get(href).cloned(), Some((NOT_FOUND.to_string(), None, None)), "{href}: {}", shown(&answer));
    }
    assert!(!answer.xml().contains("work-series@example.test") && !answer.xml().contains("Team"), "{}", shown(&answer));
}

/// H2b (S1, S3): the rows are read with the user's authority. A row that the read rule hides (the title `Hidden`), a
/// soft-deleted row and a name that no row has give 404 responses with the same bytes but the href; the twin, a row with
/// another title, gives 200 with its data.
#[test]
fn multiget_reads_through_the_rules() {
    let dav = DavApp::start_edited(hide_titled, &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.work, "hidden.ics"), &fixture("query", "q06-hidden.ics"));
    put(&client, &object(ann, &seeded.work, "shown.ics"), &fixture("query", "q06-shown.ics"));
    let allday = event_id(&dav, ann, &seeded.work, "work-allday.ics");
    web_write(
        &dav,
        ann,
        json!([{ "op": "update", "collection": "calendar/events", "id": allday, "set": { "deleted_at": 1_700_000_000_000_i64 } }]),
    );
    let shown_href = object(ann, &seeded.work, "shown.ics");
    let missing = ["hidden.ics", "work-allday.ics", "none.ics"].map(|name| object(ann, &seeded.work, name));
    let mut hrefs = vec![shown_href.clone()];
    hrefs.extend(missing.iter().cloned());
    let answer = multiget(&client, &calendar(ann, &seeded.work), "<D:getetag/><C:calendar-data/>", &hrefs);
    let found = responses_with_status(&answer);
    let (status, _, data) = found.get(&shown_href).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert_eq!(status, OK, "{}", shown(&answer));
    assert!(data.is_some_and(|data| data.contains("q06-shown")), "{}", shown(&answer));
    for href in &missing {
        assert_eq!(found.get(href).cloned(), Some((NOT_FOUND.to_string(), None, None)), "{href}: {}", shown(&answer));
    }
    let blocks = not_found_blocks(&answer, &missing);
    assert!(blocks.iter().all(|block| *block == blocks[0]), "{blocks:?}");
    assert!(!answer.xml().contains("Hidden") && !answer.xml().contains("q06-hidden"), "{}", shown(&answer));
}

/// H3 (spec 14.2; ruling 15): with `maxMultigetHrefs` 2, a multiget of three hrefs is 403
/// `number-of-matches-within-limits`; the twin, two hrefs, is 207.
#[test]
fn the_multiget_cap() {
    let dav = DavApp::start_with(&["pkg.dav.maxMultigetHrefs=2"]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let hrefs: Vec<String> =
        ["work-series.ics", "work-allday.ics", "work-todo.ics"].iter().map(|name| object(ann, &seeded.work, name)).collect();
    let path = calendar(ann, &seeded.work);
    let three = multiget(&client, &path, "<D:getetag/>", &hrefs);
    assert_eq!(three.status, 403, "{}", shown(&three));
    assert!(three.xml().contains("number-of-matches-within-limits"), "{}", shown(&three));
    let two = multiget(&client, &path, "<D:getetag/>", &hrefs[..2]);
    assert_eq!(responses(&two).len(), 2, "{}", shown(&two));
}

/// H7 (S6): Ann's multiget on `Home` that names the series of `Work`, which she can read, gives 404 for it; so does the
/// href of `Work` of a name that `Home` has too. The event of `Home` in the same multiget gives 200.
#[test]
fn an_href_of_another_calendar_is_404() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    put(&client, &object(ann, &seeded.home, "same.ics"), &fixture("query", "q06-shown.ics"));
    put(&client, &object(ann, &seeded.work, "same.ics"), &fixture("query", "q06-shown.ics"));
    let others = [object(ann, &seeded.work, "work-series.ics"), object(ann, &seeded.work, "same.ics")];
    for other in &others {
        let get = client.send("GET", other, &[], b"");
        assert_eq!(get.status, 200, "Ann reads {other}: {}", shown(&get));
    }
    let own = object(ann, &seeded.home, "home-dst-series.ics");
    let mut hrefs = vec![own.clone()];
    hrefs.extend(others.iter().cloned());
    let answer = multiget(&client, &calendar(ann, &seeded.home), "<D:getetag/><C:calendar-data/>", &hrefs);
    let found = responses_with_status(&answer);
    assert_eq!(found.get(&own).map(|(status, ..)| status.as_str()), Some(OK), "{}", shown(&answer));
    for other in &others {
        assert_eq!(found.get(other).cloned(), Some((NOT_FOUND.to_string(), None, None)), "{other}: {}", shown(&answer));
    }
    assert!(!answer.xml().contains("work-series@example.test") && !answer.xml().contains("q06-shown"), "{}", shown(&answer));
}

/// H10 (RFC 4791 9.6.5): a multiget of the Berlin series with `expand` of one week gives the instance of the week in UTC
/// with RECURRENCE-ID, the same data as `calendar-query` gives for that week.
#[test]
fn multiget_with_expand() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let (path, series) = (calendar(ann, &seeded.work), object(ann, &seeded.work, "work-series.ics"));
    let prop = r#"<C:calendar-data><C:expand start="20260126T000000Z" end="20260202T000000Z"/></C:calendar-data>"#;
    let answer = multiget(&client, &path, prop, std::slice::from_ref(&series));
    let data = responses(&answer).get(&series).and_then(|(_, data)| data.clone()).unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert!(!data.contains("RRULE") && !data.contains("VTIMEZONE"), "{data}");
    let want: std::collections::BTreeSet<String> = ["DTSTART:20260127T080000Z RECURRENCE-ID:20260127T080000Z".to_string()].into();
    assert_eq!(instances(&data), want, "{data}");
    let filter = r#"<C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:time-range start="20260126T000000Z" end="20260202T000000Z"/></C:comp-filter></C:comp-filter>"#;
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop>{prop}</D:prop><C:filter>{filter}</C:filter></C:calendar-query>"#
    );
    let query = client.send("REPORT", &path, &[("Content-Type", "application/xml"), ("Depth", "1")], body.as_bytes());
    let queried = responses(&query).get(&series).and_then(|(_, data)| data.clone());
    assert_eq!(queried, Some(data), "the data of calendar-query");
}

/// Write the text of the fixture `query/<name>` by the web into the row of `new.ics` of `Work` (a PUT first), as in
/// Q10. Gives the href of the row.
fn web_text(dav: &DavApp, client: &DavClient, name: &str) -> String {
    let (ann, work) = (&dav.seeded.ann, &dav.seeded.work);
    let href = object(ann, work, "new.ics");
    put(client, &href, &fixture("put", "u01-new.ics"));
    let id = event_id(dav, ann, work, "new.ics");
    let text = String::from_utf8(fixture("query", name)).unwrap_or_default();
    web_write(dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": id, "set": { "ics": text } }]));
    href
}

/// H11 (ruling T9-A; S32): a readable row whose stored text does not parse is never 404 in a multiget. With no `expand`
/// and no `limit-recurrence-set`, the `calendar-data` is the GET body and the ETag is the GET ETag, also with a `comp`
/// selection.
#[test]
fn an_unreadable_text_gives_its_get_bytes() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let href = web_text(&dav, &client, "q10-unreadable.ics");
    let get = client.send("GET", &href, &[], b"");
    assert_eq!(get.status, 200, "{}", shown(&get));
    let want = (OK.to_string(), get.header("etag").map(str::to_string), Some(String::from_utf8(get.body.clone()).unwrap_or_default()));
    let path = calendar(&dav.seeded.ann, &dav.seeded.work);
    for data in ["<C:calendar-data/>", r#"<C:calendar-data><C:comp name="VCALENDAR"/></C:calendar-data>"#] {
        let answer = multiget(&client, &path, &format!("<D:getetag/>{data}"), std::slice::from_ref(&href));
        assert_eq!(responses_with_status(&answer).get(&href).cloned(), Some(want.clone()), "{data}: {}", shown(&answer));
    }
}

/// H12 (ruling T9-A): with `expand`, a readable row whose text does not parse, or whose times cannot be read (a zone that
/// no table has), gives `getetag` in a 200 propstat and `calendar-data` in its own 500 propstat, with no data.
#[test]
fn an_unexpandable_text_gives_a_500_propstat() {
    let prop = r#"<D:getetag/><C:calendar-data><C:expand start="20260713T000000Z" end="20260720T000000Z"/></C:calendar-data>"#;
    for name in ["q10-unreadable.ics", "q10-unknown-zone.ics"] {
        let dav = DavApp::start();
        let client = dav.client(ANN);
        let href = web_text(&dav, &client, name);
        let answer = multiget(&client, &calendar(&dav.seeded.ann, &dav.seeded.work), prop, std::slice::from_ref(&href));
        let (status, etag, data) = responses_with_status(&answer).get(&href).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
        assert_eq!((status.as_str(), etag.is_some(), data), (OK, true, None), "{name}: {}", shown(&answer));
        let block = response_blocks(&answer).concat();
        assert!(
            block.contains("<C:calendar-data/></D:prop><D:status>HTTP/1.1 500 Internal Server Error</D:status>"),
            "{name}: {}",
            shown(&answer)
        );
    }
}

/// H13 (P6; S16): the answer body is at most 64 MiB. One object of about 10 MB named seven times with `calendar-data` is
/// 507 `number-of-matches-within-limits` (the bound before each response is added); so are seven spellings of its href
/// (the bound before each response of a group is kept). The twins, six hrefs and six spellings, are 207.
#[test]
fn the_answer_bound_is_507() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let text = dav_support::report::large_text(&fixture("query", "q08-large-head.ics"), 0);
    assert!(text.len() > 10_000_000 && text.len() <= 10_485_760, "{}", text.len());
    put(&client, &object(ann, &seeded.home, "large-0.ics"), &text);
    let path = calendar(ann, &seeded.home);
    let same = vec![object(ann, &seeded.home, "large-0.ics"); 7];
    // Each spelling encodes one more byte of the name: the same object for the parser of the path.
    let spellings: Vec<String> = (0..7)
        .map(|at| {
            let name: String =
                "large-0.ics".char_indices().map(|(i, c)| if i == at { format!("%{:02X}", c as u32) } else { c.to_string() }).collect();
            object(ann, &seeded.home, &name)
        })
        .collect();
    for hrefs in [&same, &spellings] {
        let seven = multiget(&client, &path, "<D:getetag/><C:calendar-data/>", hrefs);
        assert_eq!(seven.status, 507, "{} {}", seven.status, hrefs[1]);
        assert!(seven.xml().contains("number-of-matches-within-limits"), "{}", hrefs[1]);
        let six = multiget(&client, &path, "<D:getetag/><C:calendar-data/>", &hrefs[..6]);
        assert_eq!(six.status, 207, "{} {}", six.status, hrefs[1]);
        assert_eq!(response_blocks(&six).len(), 6, "{}", hrefs[1]);
    }
}

/// N2 (P6; S16): with `maxAnswerBytes` 1024, a multiget that names `work-todo.ics` five times with `calendar-data` is 507
/// `number-of-matches-within-limits`; the twin, one href with `getetag` only, is 207 within the bound.
#[test]
fn the_answer_bound_is_a_setting() {
    let dav = DavApp::start_with(&["pkg.dav.maxAnswerBytes=1024"]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = calendar(ann, &seeded.work);
    let five = vec![object(ann, &seeded.work, "work-todo.ics"); 5];
    let over = multiget(&client, &path, "<D:getetag/><C:calendar-data/>", &five);
    assert_eq!(over.status, 507, "{}", shown(&over));
    assert!(over.xml().contains("number-of-matches-within-limits"), "{}", shown(&over));
    let one = multiget(&client, &path, "<D:getetag/>", &five[..1]);
    assert_eq!(one.status, 207, "{}", shown(&one));
    assert_eq!(response_blocks(&one).len(), 1, "{}", shown(&one));
    assert!(one.body.len() <= 1024, "{} bytes", one.body.len());
}

/// Final review A, I1 (ruling T9-A; S33): a failed `read` hook is a fault, not a refusal. A multiget that names a web-made
/// event whose hook throws gives that href no 404: its `getetag` and `calendar-data` are in a 500 propstat, with no
/// data. The twin, a web-made event whose hook passes, is 200 with its data. A `calendar-query` leaves the failed row
/// out (no 404 for it) with one `warn` line `dav_read_hook_failed` that names the row.
#[test]
fn a_failed_read_hook_is_never_404() {
    let (dav, log) = DavApp::start_logged(dav_support::read_hook_throws);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let row = |key: &str, title: &str| {
        json!({
            "id": test_id(key), "calendar": seeded.work, "ical_uid": format!("{key}@example.test"), "kind": "VEVENT",
            "title": title, "start": 1_784_116_800_000_i64, "ends": 1_784_120_400_000_i64, "all_day": false,
        })
    };
    let inserts: Vec<Value> = [row("i1-ok", "Lunch"), row("i1-throws", "Throws")]
        .into_iter()
        .map(|row| json!({ "op": "insert", "collection": "calendar/events", "row": row }))
        .collect();
    web_write(&dav, ann, Value::Array(inserts));
    let ok = object(ann, &seeded.work, &format!("{}.ics", test_id("i1-ok")));
    let throws = object(ann, &seeded.work, &format!("{}.ics", test_id("i1-throws")));
    let path = calendar(ann, &seeded.work);

    let answer = multiget(&client, &path, "<D:getetag/><C:calendar-data/>", &[ok.clone(), throws.clone()]);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let found = responses_with_status(&answer);
    let ok_answer = found.get(&ok).cloned().unwrap_or_else(|| panic!("{}", shown(&answer)));
    assert!(ok_answer.0 == OK && ok_answer.1.is_some() && ok_answer.2.is_some(), "{}", shown(&answer));
    let failed = response_blocks(&answer)
        .into_iter()
        .find(|block| block.contains(&format!("<D:href>{throws}</D:href>")))
        .unwrap_or_else(|| panic!("no response of the failed row: {}", shown(&answer)));
    assert!(!failed.contains(NOT_FOUND) && !failed.contains("VCALENDAR"), "{failed}");
    assert!(failed.contains("<D:getetag/><C:calendar-data/></D:prop><D:status>HTTP/1.1 500 Internal Server Error</D:status>"), "{failed}");

    let filter = r#"<C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"/></C:comp-filter>"#;
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/></D:prop><C:filter>{filter}</C:filter></C:calendar-query>"#
    );
    let query = client.send("REPORT", &path, &[("Content-Type", "application/xml"), ("Depth", "1")], body.as_bytes());
    assert_eq!(query.status, 207, "{}", shown(&query));
    let listed = responses(&query);
    assert!(listed.contains_key(&ok) && !listed.contains_key(&throws), "{}", shown(&query));
    let lines = log.stop(dav);
    let warned: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_read_hook_failed").collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert_eq!(warned[0]["fields"]["row"], json!(test_id("i1-throws")), "{}", warned[0]);
}
