//! The calendar entries, the calendar homes, the calendars and MKCALENDAR of the DAV package (plan dav-3, Task 3, K1-K10;
//! DAV spec sections 9.2, 9.6, 10.1, 12, 13.2 and 14.1; plan rulings 10 and 11, P12; plan dav-2 ruling 23).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer or the end of a process. No
//! password and no `Authorization` header goes into a failure message: each assert names a status, a header of the
//! answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeSet;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The namespaces of each request body of this file.
const NAMESPACES: &str = r#"xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:A="http://apple.com/ns/ical/" xmlns:CS="http://calendarserver.org/ns/" xmlns:X="urn:x""#;

/// The client segment of K3 (a UUID, as Apple makes it).
const SEGMENT: &str = "9F3B1C2A-0000-4000-8000-000000000001";

/// A VTIMEZONE of Europe/Berlin, as a client sends it in `calendar-timezone`.
const BERLIN: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\n\
END:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nTZOFFSETFROM:+0100\r\n\
TZOFFSETTO:+0200\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\nEND:VCALENDAR\r\n";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// A `PROPFIND` of `path` with `depth` and the inner XML `props` of `D:prop`.
fn propfind(client: &DavClient, path: &str, depth: &str, props: &str) -> DavAnswer {
    let body = format!(r#"<?xml version="1.0" encoding="utf-8"?><D:propfind {NAMESPACES}><D:prop>{props}</D:prop></D:propfind>"#);
    client.send("PROPFIND", path, &[("Content-Type", "application/xml"), ("Depth", depth)], body.as_bytes())
}

/// A `PROPPATCH` of `path` that sets the inner XML `props`.
fn proppatch(client: &DavClient, path: &str, props: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate {NAMESPACES}><D:set><D:prop>{props}</D:prop></D:set></D:propertyupdate>"#
    );
    client.send("PROPPATCH", path, &[("Content-Type", "application/xml")], body.as_bytes())
}

/// A `MKCALENDAR` of `path` that sets the inner XML `props`.
fn mkcalendar(client: &DavClient, path: &str, props: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:mkcalendar {NAMESPACES}><D:set><D:prop>{props}</D:prop></D:set></C:mkcalendar>"#
    );
    client.send("MKCALENDAR", path, &[("Content-Type", "application/xml")], body.as_bytes())
}

/// The hrefs of the responses of a multistatus, as a set.
fn hrefs(xml: &str) -> BTreeSet<String> {
    xml.split("<D:response>")
        .skip(1)
        .filter_map(|part| part.strip_prefix("<D:href>")?.split("</D:href>").next())
        .map(str::to_string)
        .collect()
}

/// The response of `href` in a multistatus.
fn response_of<'a>(xml: &'a str, href: &str) -> Option<&'a str> {
    xml.split("<D:response>").skip(1).find(|part| part.starts_with(&format!("<D:href>{href}</D:href>")))
}

/// The status of the propstat that holds `element` (the start of a property element), or `None` when no propstat has it.
fn status_of(xml: &str, element: &str) -> Option<u16> {
    xml.split("<D:propstat>").skip(1).find(|part| part.contains(element)).and_then(|part| {
        let status = part.split("<D:status>HTTP/1.1 ").nth(1)?;
        status.get(..3)?.parse().ok()
    })
}

/// The inner XML of the first element `tag` (a prefixed name) of `xml`.
fn inner<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    xml.split(&format!("<{tag}>")).nth(1)?.split(&format!("</{tag}>")).next()
}

/// The privilege names of a `current-user-privilege-set` in `xml`, in order.
fn privileges(xml: &str) -> Vec<String> {
    let Some(set) = inner(xml, "D:current-user-privilege-set") else { return Vec::new() };
    set.split("<D:privilege><D:").skip(1).filter_map(|part| part.split("/>").next()).map(str::to_string).collect()
}

/// The row `id` of `collection` that a sync read of `user` gives.
fn row(dav: &DavApp, user: &str, collection: &str, id: &str) -> Option<Value> {
    dav.sync_rows(user, collection).into_iter().find(|row| row["id"] == id)
}

/// The rows of `calendar/calendars` that Ann reads and whose name is `name`.
fn calendars_named(dav: &DavApp, name: &str) -> Vec<Value> {
    dav.sync_rows(&dav.seeded.ann, "calendar/calendars").into_iter().filter(|row| row["name"] == name).collect()
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// The text of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// The path of the calendar `id` of the entry `calendar` in the home of `user`.
fn calendar_path(user: &str, id: &str) -> String {
    format!("/dav/cal/{user}/calendar/{id}/")
}

/// K1 (spec 10.1, 14.1): the set of Ann's `Depth: 1` of her home is `Work`, `Home`, `Bob` (shared to her), `inbox/`
/// and `outbox/`; Bob's calendars are `Bob` and `Home` (shared to him). The inbox and the outbox have their resource
/// types.
#[test]
fn the_home_lists_own_and_shared_calendars() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let home = format!("/dav/cal/{ann}/");
    let answer = propfind(&dav.client(ANN), &home, "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let want: BTreeSet<String> = [
        home.clone(),
        calendar_path(ann, &seeded.work),
        calendar_path(ann, &seeded.home),
        calendar_path(ann, &seeded.bob_cal),
        format!("{home}inbox/"),
        format!("{home}outbox/"),
    ]
    .into_iter()
    .collect();
    assert_eq!(hrefs(&xml), want, "{xml}");
    let work = response_of(&xml, &calendar_path(ann, &seeded.work)).unwrap_or_default();
    assert!(work.contains("<D:resourcetype><D:collection/><C:calendar/></D:resourcetype>"), "{xml}");
    let inbox = response_of(&xml, &format!("{home}inbox/")).unwrap_or_default();
    assert!(inbox.contains("<C:schedule-inbox/>"), "{xml}");
    let outbox = response_of(&xml, &format!("{home}outbox/")).unwrap_or_default();
    assert!(outbox.contains("<C:schedule-outbox/>"), "{xml}");

    let bob_home = format!("/dav/cal/{bob}/");
    let answer = propfind(&dav.client(BOB), &bob_home, "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let calendars: BTreeSet<String> = hrefs(&answer.xml()).into_iter().filter(|href| href.contains("/calendar/")).collect();
    let want: BTreeSet<String> = [calendar_path(bob, &seeded.bob_cal), calendar_path(bob, &seeded.home)].into_iter().collect();
    assert_eq!(calendars, want, "{}", shown(&answer));
}

/// K2 (spec 14.1): each property of a calendar on `Work`, with its value; `getctag` and `sync-token` are 200 (Task 9c;
/// their values: `dav_cal_sync`). `schedule-default-calendar-URL` of Ann's home is `Work`, and her principal has its
/// `calendar-home-set`.
#[test]
fn a_calendar_has_the_spec_properties() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let ann = &seeded.ann;
    let client = dav.client(ANN);
    let work = calendar_path(ann, &seeded.work);
    let props = "<D:resourcetype/><D:displayname/><C:calendar-description/><A:calendar-color/><A:calendar-order/>\
        <C:calendar-timezone/><C:supported-calendar-component-set/><C:supported-calendar-data/><C:max-resource-size/>\
        <C:max-instances/><C:min-date-time/><C:max-date-time/><C:schedule-calendar-transp/><D:current-user-privilege-set/>\
        <D:supported-report-set/><CS:getctag/><D:sync-token/>";
    let answer = propfind(&client, &work, "0", props);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let expected = [
        ("D:resourcetype", "<D:collection/><C:calendar/>"),
        ("D:displayname", "Work"),
        ("A:calendar-color", "#1e66f5"),
        ("A:calendar-order", "1"),
        ("C:supported-calendar-component-set", "<C:comp name=\"VEVENT\"/><C:comp name=\"VTODO\"/>"),
        ("C:supported-calendar-data", "<C:calendar-data content-type=\"text/calendar\" version=\"2.0\"/>"),
        ("C:max-resource-size", "10485760"),
        ("C:max-instances", "100000"),
        ("C:min-date-time", "19000101T000000Z"),
        ("C:max-date-time", "21001231T235959Z"),
        ("C:schedule-calendar-transp", "<C:opaque/>"),
    ];
    for (tag, value) in expected {
        assert_eq!(inner(&xml, tag), Some(value), "{tag}: {xml}");
        assert_eq!(status_of(&xml, &format!("<{tag}")), Some(200), "{tag}: {xml}");
    }
    let timezone = inner(&xml, "C:calendar-timezone").unwrap_or_default();
    for part in ["BEGIN:VCALENDAR", "BEGIN:VTIMEZONE", "TZID:Europe/Berlin", "END:VTIMEZONE", "END:VCALENDAR"] {
        assert!(timezone.contains(part), "{part}: {xml}");
    }
    assert_eq!(
        privileges(&xml),
        ["read", "read-current-user-privilege-set", "write-content", "bind", "unbind", "write-properties"],
        "{xml}"
    );
    let reports = inner(&xml, "D:supported-report-set").unwrap_or_default();
    for report in ["<C:calendar-query/>", "<C:calendar-multiget/>", "<C:free-busy-query/>", "<D:sync-collection/>"] {
        assert!(reports.contains(&format!("<D:supported-report><D:report>{report}</D:report></D:supported-report>")), "{report}: {xml}");
    }
    assert_eq!(status_of(&xml, "<C:calendar-description"), Some(404), "{xml}");
    for present in ["<CS:getctag", "<D:sync-token"] {
        assert_eq!(status_of(&xml, present), Some(200), "{present}: {xml}");
    }

    let answer = propfind(&client, &format!("/dav/cal/{ann}/"), "0", "<C:schedule-default-calendar-URL/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let default = inner(&answer.xml(), "C:schedule-default-calendar-URL").map(str::to_string);
    assert_eq!(default, Some(format!("<D:href>{work}</D:href>")), "{}", shown(&answer));
    let answer = propfind(&client, &format!("/dav/principals/{ann}/"), "0", "<C:calendar-home-set/>");
    let home_set = inner(&answer.xml(), "C:calendar-home-set").map(str::to_string);
    assert_eq!(home_set, Some(format!("<D:href>/dav/cal/{ann}/</D:href>")), "{}", shown(&answer));
}

/// K3 (ruling 11, P12; dav-2 ruling 23): Ann's MKCALENDAR at a client segment makes a row with a ULID id, the name and
/// the zone of its VTIMEZONE, and the segment path gives it; a second MKCALENDAR there is 405; two at the same time never
/// make two rows (no hold seam: this run is no proof of S23, which the one `batch_also` holds); another entry name is
/// 403; a path of Bob's home is 404.
#[test]
fn mkcalendar_makes_a_calendar() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let ann = &seeded.ann;
    let client = dav.client(ANN);
    let path = format!("/dav/cal/{ann}/calendar/{SEGMENT}/");
    let props = format!("<D:displayname>Client</D:displayname><C:calendar-timezone>{BERLIN}</C:calendar-timezone>");
    let answer = mkcalendar(&client, &path, &props);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let made = calendars_named(&dav, "Client");
    assert_eq!(made.len(), 1, "{made:?}");
    let id = made[0]["id"].as_str().unwrap_or_default().to_string();
    assert!(id.len() == 26 && id.bytes().all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase()), "a ULID id: {id}");
    assert_eq!((&made[0]["timezone"], &made[0]["owner"]), (&json!("Europe/Berlin"), &json!(ann)), "{made:?}");

    let answer = propfind(&client, &path, "0", "<D:displayname/><D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(inner(&answer.xml(), "D:displayname"), Some("Client"), "{}", shown(&answer));
    let answer = propfind(&client, &calendar_path(ann, &id), "0", "<D:displayname/>");
    assert_eq!(inner(&answer.xml(), "D:displayname"), Some("Client"), "the row id path too: {}", shown(&answer));
    let answer = mkcalendar(&client, &path, "<D:displayname>Again</D:displayname>");
    assert_eq!(answer.status, 405, "{}", shown(&answer));
    assert!(calendars_named(&dav, "Again").is_empty());

    let race = format!("/dav/cal/{ann}/calendar/race-segment/");
    let statuses: BTreeSet<u16> = std::thread::scope(|scope| {
        let run = || mkcalendar(&dav.client(ANN), &race, "<D:displayname>Race</D:displayname>").status;
        let runs: Vec<_> = (0..2).map(|_| ferrobase_log::spawn_scoped(scope, run)).collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    assert!(statuses.contains(&201), "{statuses:?}");
    assert_eq!(calendars_named(&dav, "Race").len(), 1, "two MKCALENDAR of one segment make one row");

    let answer = mkcalendar(&client, &format!("/dav/cal/{ann}/other/seg-other/"), "<D:displayname>Other</D:displayname>");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    let answer = mkcalendar(&client, &format!("/dav/cal/{}/calendar/seg-bob/", seeded.bob), "<D:displayname>Bobs</D:displayname>");
    assert_eq!(answer.status, 404, "{}", shown(&answer));
    assert!(calendars_named(&dav, "Other").is_empty() && calendars_named(&dav, "Bobs").is_empty());
    let bob_rows = dav.sync_rows(&seeded.bob, "calendar/calendars");
    assert!(!bob_rows.iter().any(|row| row["name"] == "Bobs"), "{bob_rows:?}");
}

/// P12 (S20): a user with 1000 live calendars gets 403 `dav_calendar_limit`; the twin, at 999, makes the 1000th. Fix
/// round 1: at 999, of four MKCALENDAR at one time, one makes the 1000th and three get 403.
#[test]
fn the_calendar_limit_holds() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    // Ann owns `Work` and `Home`: 997 more make 999.
    for batch in 0..10 {
        let count = if batch == 9 { 97 } else { 100 };
        let ops: Vec<Value> = (0..count)
            .map(|index| {
                let id = ferrobase_sync::test_support::test_id(&format!("limit-{batch}-{index}"));
                json!({ "op": "insert", "collection": "calendar/calendars", "row": { "id": id, "owner": ann, "name": "Many" } })
            })
            .collect();
        web_write(&dav, &ann, Value::Array(ops));
    }
    let client = dav.client(ANN);
    let mut statuses: Vec<u16> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..4)
            .map(|index| {
                let (client, path) = (dav.client(ANN), format!("/dav/cal/{ann}/calendar/seg-last-{index}/"));
                ferrobase_log::spawn_scoped(scope, move || mkcalendar(&client, &path, "<D:displayname>Last</D:displayname>").status)
            })
            .collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 403, 403, 403], "one 1000th");
    assert_eq!(calendars_named(&dav, "Last").len(), 1);
    let answer = mkcalendar(&client, &format!("/dav/cal/{ann}/calendar/seg-1000/"), "<D:displayname>Over</D:displayname>");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_calendar_limit"), "{}", shown(&answer));
    assert!(calendars_named(&dav, "Over").is_empty());
}

/// K4 (spec 12, ruling 10): Bob, a reader of `Home`, has `read` only and his PROPPATCH of `displayname` is 403
/// `need-privileges`; Ann's passes and renames the row.
#[test]
fn a_reader_sees_read_only() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let bob_path = calendar_path(&seeded.bob, &seeded.home);
    let bob = dav.client(BOB);
    let answer = propfind(&bob, &bob_path, "0", "<D:current-user-privilege-set/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(privileges(&answer.xml()), ["read", "read-current-user-privilege-set"], "{}", shown(&answer));
    let answer = proppatch(&bob, &bob_path, "<D:displayname>Mine</D:displayname>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(403), "{xml}");
    assert!(xml.contains("<D:need-privileges/>"), "{xml}");
    assert_eq!(row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).map(|row| row["name"].clone()), Some(json!("Home")));

    let ann_path = calendar_path(&seeded.ann, &seeded.home);
    let answer = proppatch(&dav.client(ANN), &ann_path, "<D:displayname>Family</D:displayname>");
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(200), "{}", shown(&answer));
    assert_eq!(row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).map(|row| row["name"].clone()), Some(json!("Family")));
}

/// The `dav_mapping_invalid` lines of `lines`.
fn invalid_lines(lines: &[Value]) -> Vec<&Value> {
    lines.iter().filter(|line| line["fields"]["event"] == "dav_mapping_invalid").collect()
}

/// The hrefs of Ann's home with `Depth: 1` in `dav`, but the home itself.
fn ann_members(dav: &DavApp) -> BTreeSet<String> {
    let home = format!("/dav/cal/{}/", dav.seeded.ann);
    let answer = propfind(&dav.client(ANN), &home, "1", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    hrefs(&answer.xml()).into_iter().filter(|href| *href != home).collect()
}

/// An edit of the files of the test app before it starts.
type AppEdit = fn(&Path);

/// K5 (spec 9.6, ruling 19; S30): an entry that maps `start` to a text, an entry whose `href` has no unique index on
/// (parent, href), and an entry whose enum `component` has no `VTODO` are each left out with one `dav_mapping_invalid`
/// line that names the key, and the home holds none of its calendars. The twin: K1, where the entry serves.
#[test]
fn a_bad_calendar_entry_is_left_out() {
    let server = "packages/calendar/server/index.ts";
    let cases: [(&str, AppEdit); 3] = [
        ("index.start", |app| replace_in(app, "packages/calendar/server/index.ts", "start: 'start'", "start: 'title'")),
        ("objects.href", |app| replace_in(app, "packages/calendar/server/index.ts", "href: 'dav_name'", "href: 'location'")),
        ("index.component", |app| {
            replace_in(app, "packages/calendar/schema.ts", "enumOf(['VEVENT', 'VTODO']", "enumOf(['VEVENT', 'VJOURNAL']");
            replace_in(app, "packages/calendar/migrations/0001_init.sql", "('VEVENT', 'VTODO')", "('VEVENT', 'VJOURNAL')");
            replace_in(app, "packages/calendar/seed.ts", "kind: 'VTODO'", "kind: 'VEVENT'");
        }),
    ];
    for (field, edit) in cases {
        let (dav, log) = DavApp::start_logged(edit);
        let ann = dav.seeded.ann.clone();
        let members = ann_members(&dav);
        let want: BTreeSet<String> = [format!("/dav/cal/{ann}/inbox/"), format!("/dav/cal/{ann}/outbox/")].into_iter().collect();
        assert_eq!(members, want, "{field}: the home holds no calendar of the entry");
        let answer = propfind(&dav.client(ANN), &calendar_path(&ann, &dav.seeded.work), "0", "<D:displayname/>");
        assert_eq!(answer.status, 404, "{field}: {}", shown(&answer));
        let lines = log.stop(dav);
        let invalid = invalid_lines(&lines);
        assert_eq!(invalid.len(), 1, "{field} ({server}): {invalid:?}");
        let fields = &invalid[0]["fields"];
        assert_eq!((fields["entry"].as_str(), fields["field"].as_str()), (Some("calendar"), Some(field)), "{}", invalid[0]);
    }
}

/// K6 (spec 12; S3): after a web write of `deleted_at` on `Home`, it leaves Bob's home, and its path is 404 with the same
/// bytes as a path of no row.
#[test]
fn a_soft_deleted_calendar_is_missing() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let bob = dav.client(BOB);
    let path = calendar_path(&seeded.bob, &seeded.home);
    assert_eq!(propfind(&bob, &path, "0", "<D:displayname/>").status, 207, "the twin: the live calendar");
    let ops =
        json!([{ "op": "update", "collection": "calendar/calendars", "id": seeded.home, "set": { "deleted_at": 1_700_000_000_000_i64 } }]);
    web_write(&dav, &seeded.ann, ops);
    let answer = propfind(&bob, &format!("/dav/cal/{}/", seeded.bob), "1", "<D:resourcetype/>");
    assert!(!hrefs(&answer.xml()).contains(&path), "{}", shown(&answer));
    let deleted = propfind(&bob, &path, "0", "<D:displayname/>");
    let missing = propfind(&bob, &calendar_path(&seeded.bob, "01JZZZZZZZZZZZZZZZZZZZZZZZ"), "0", "<D:displayname/>");
    assert_eq!(deleted.status, 404, "{}", shown(&deleted));
    assert_eq!((deleted.status, deleted.body), (missing.status, missing.body));
}

/// K7 (S10): Bob's members row of `Home` has the color `#ff0000`: Bob's `calendar-color` of `Home` is it, Ann's is the
/// calendar's; Bob's PROPPATCH of `calendar-color` changes his members row, not the calendar row.
#[test]
fn the_member_color_wins() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let member = ferrobase_data::seed::seed_row_id("calendar", dav_support::SEED_ENV, "home-bob").unwrap();
    let ops = json!([{ "op": "update", "collection": "calendar/members", "id": member, "set": { "color": "#ff0000" } }]);
    web_write(&dav, &seeded.bob, ops);
    let color = |client: &DavClient, user: &str| {
        let answer = propfind(client, &calendar_path(user, &seeded.home), "0", "<A:calendar-color/>");
        inner(&answer.xml(), "A:calendar-color").map(str::to_string)
    };
    let bob = dav.client(BOB);
    assert_eq!(color(&bob, &seeded.bob).as_deref(), Some("#ff0000"));
    assert_eq!(color(&dav.client(ANN), &seeded.ann).as_deref(), Some("#40a02b"));

    let answer = proppatch(&bob, &calendar_path(&seeded.bob, &seeded.home), "<A:calendar-color>#00ff00</A:calendar-color>");
    assert_eq!(status_of(&answer.xml(), "<A:calendar-color"), Some(200), "{}", shown(&answer));
    let member_row = row(&dav, &seeded.bob, "calendar/members", &member).unwrap_or_default();
    assert_eq!(member_row["color"], "#00ff00", "{member_row}");
    let calendar = row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).unwrap_or_default();
    assert_eq!(calendar["color"], "#40a02b", "{calendar}");
    assert_eq!(color(&bob, &seeded.bob).as_deref(), Some("#00ff00"));
}

/// K8 (RFC 5689; spec 13.2): an extended MKCOL with `calendar` at a calendar path makes a calendar (201 and the row); a
/// plain MKCOL there is 403.
#[test]
fn extended_mkcol_makes_a_calendar() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    let client = dav.client(ANN);
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:mkcol {NAMESPACES}><D:set><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Extended</D:displayname></D:prop></D:set></D:mkcol>"#
    );
    let path = format!("/dav/cal/{ann}/calendar/seg-extended/");
    let answer = client.send("MKCOL", &path, &[("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert_eq!(calendars_named(&dav, "Extended").len(), 1);
    assert_eq!(inner(&propfind(&client, &path, "0", "<D:displayname/>").xml(), "D:displayname"), Some("Extended"));

    let answer = client.send("MKCOL", &format!("/dav/cal/{ann}/calendar/seg-plain/"), &[], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
}

/// The count of the `_dav_props` rows of `resource` (each user's), read from the database of `dav`.
fn props_rows(dav: &DavApp, resource: &str) -> i64 {
    let conn = ferrobase_data::connection::open(dav.data.path().join("db/data.sqlite")).unwrap();
    conn.query_row("SELECT count(*) FROM _dav_props WHERE resource = ?1", [resource], |row| row.get(0)).unwrap()
}

/// S26 (spec 13.2): Bob, a reader of `Home`, cannot DELETE it (403 `need-privileges`); Ann's DELETE is 204, sets
/// `deleted_at` on the row, and deletes the dead properties of `Home` in the same transaction; the path is then 404.
#[test]
fn a_calendar_delete_removes_its_properties() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, path) = (dav.client(ANN), calendar_path(&seeded.ann, &seeded.home));
    let answer = proppatch(&ann, &path, "<X:color>blue</X:color>");
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));
    let key = format!("calendar:{}", seeded.home);
    assert_eq!(props_rows(&dav, &key), 1);

    let answer = dav.client(BOB).send("DELETE", &calendar_path(&seeded.bob, &seeded.home), &[], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    assert_eq!(row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).map(|row| row["deleted_at"].clone()), Some(Value::Null));

    let answer = ann.send("DELETE", &path, &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let deleted = row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).unwrap_or_default();
    assert!(deleted["deleted_at"].is_i64(), "{deleted}");
    assert_eq!(props_rows(&dav, &key), 0, "the properties go with the row");
    assert_eq!(propfind(&ann, &path, "0", "<D:displayname/>").status, 404);
}

/// The answer of the trim of the test seam (`POST /dav/_test/trim`).
fn trim(dav: &DavApp) -> Value {
    let answer = dav.client(ANN).anonymous().send("POST", "/dav/_test/trim", &[], b"");
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    serde_json::from_slice(&answer.body).unwrap_or_else(|_| panic!("no JSON answer: {}", shown(&answer)))
}

/// K9 (D8; S28): a `dav.files` entry and the `dav.calendars` entry both have the name `calendar`. Ann's dead property of
/// `Work` and the segment of her new calendar stay after the trim. The twin: her dead property of `Home`, which the web
/// app deletes, goes.
#[test]
fn the_trim_keeps_a_calendar_of_a_file_entry_name() {
    let dav = DavApp::start_edited(|app| replace_in(app, "packages/drive/server/index.ts", "name: 'drive'", "name: 'calendar'"), &[]);
    let seeded = &dav.seeded;
    let ann = &seeded.ann;
    let client = dav.client(ANN);
    for id in [&seeded.work, &seeded.home] {
        let answer = proppatch(&client, &calendar_path(ann, id), "<X:color>blue</X:color>");
        assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));
    }
    let segment = format!("/dav/cal/{ann}/calendar/seg-trim/");
    assert_eq!(mkcalendar(&client, &segment, "<D:displayname>Kept</D:displayname>").status, 201);
    web_write(&dav, ann, json!([{ "op": "delete", "collection": "calendar/calendars", "id": seeded.home }]));
    assert_eq!(trim(&dav), json!({ "removed": 1, "names": 0 }), "only the property of the gone calendar goes");
    let answer = propfind(&client, &calendar_path(ann, &seeded.work), "0", "<X:color/>");
    assert!(answer.xml().contains(">blue</color>"), "{}", shown(&answer));
    let answer = propfind(&client, &segment, "0", "<D:displayname/>");
    assert_eq!(inner(&answer.xml(), "D:displayname"), Some("Kept"), "{}", shown(&answer));
}

/// K10 (D6): after the mapping step with a calendar entry, the live watches of `dav` are the folder watch of `drive`,
/// the calendar watch of `calendar` (objects collection, objects parent), and (dav-4 Task 2) the card watch of
/// `contacts`. No sync token is made or followed (the ordering rule; the token check is in Task 9c, H5).
#[test]
fn the_folder_watches_stay() {
    let dav = DavApp::start();
    let answer = propfind(&dav.client(ANN), &format!("/dav/cal/{}/", dav.seeded.ann), "0", "<D:resourcetype/>");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let DavApp { data, server, .. } = dav;
    drop(server);
    let conn = ferrobase_data::connection::open(data.path().join("db/data.sqlite")).unwrap();
    let watches: BTreeSet<(String, String)> = conn
        .prepare("SELECT collection, scope_column FROM _horizons WHERE live = 1 AND package = 'dav'")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let want: BTreeSet<(String, String)> = [("calendar/events", "calendar"), ("contacts/cards", "book"), ("drive/items", "parent")]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert_eq!(watches, want);
}

/// The update rule of `calendar/calendars` in the copy of fix round 1: a member may update the calendar row too.
const MEMBER_UPDATE: &str = "update: (calendar): RuleExpr =>\n            or(eq(calendar.owner, user.id), exists(members, (member) => \
and(eq(member.calendar, calendar.id), eq(member.user, user.id)))),";

/// S10 (fix round 1): with an entry whose members map has no `color`, a member who is not the owner cannot change the
/// color of the calendar, also when the update rule lets the member write the calendar row: 403 `need-privileges`, and
/// the row keeps its color. The twin: the same member renames the calendar (the rule lets it), 200.
#[test]
fn a_member_with_no_color_column_cannot_change_the_color() {
    let dav = DavApp::start_edited(
        |app| {
            replace_in(app, "packages/calendar/server/index.ts", ", user: 'user', color: 'color' }", ", user: 'user' }");
            replace_in(app, "packages/calendar/schema.ts", "update: (calendar): RuleExpr => eq(calendar.owner, user.id),", MEMBER_UPDATE);
        },
        &[],
    );
    let seeded = &dav.seeded;
    let (bob, path) = (dav.client(BOB), calendar_path(&seeded.bob, &seeded.home));
    let answer = proppatch(&bob, &path, "<A:calendar-color>#00ff00</A:calendar-color>");
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<A:calendar-color"), Some(403), "{}", shown(&answer));
    assert!(xml.contains("<D:need-privileges/>"), "{xml}");
    assert_eq!(row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).map(|row| row["color"].clone()), Some(json!("#40a02b")));

    let answer = proppatch(&bob, &path, "<D:displayname>Shared</D:displayname>");
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(200), "{}", shown(&answer));
    assert_eq!(row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).map(|row| row["name"].clone()), Some(json!("Shared")));
}

/// S10 (fix round 1): an empty color of the members row is no color: the member sees the color of the calendar. The twin
/// is K7, where the row has a color.
#[test]
fn an_empty_member_color_is_not_served() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let member = ferrobase_data::seed::seed_row_id("calendar", dav_support::SEED_ENV, "home-bob").unwrap();
    web_write(&dav, &seeded.bob, json!([{ "op": "update", "collection": "calendar/members", "id": member, "set": { "color": "" } }]));
    let answer = propfind(&dav.client(BOB), &calendar_path(&seeded.bob, &seeded.home), "0", "<A:calendar-color/>");
    assert_eq!(inner(&answer.xml(), "A:calendar-color"), Some("#40a02b"), "{}", shown(&answer));
}

/// D8 (fix round 1): a dead property of an object (a key `calendar:<event id>`; DAV writes them from Task 5) stays after
/// the trim while the event exists; the twin, a key whose id no collection of the entry has, goes. The rows are put in
/// `_dav_props` with static SQL: no path of this task writes the property of an object.
#[test]
fn the_trim_keeps_the_properties_of_an_object() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let conn = ferrobase_data::connection::open(dav.data.path().join("db/data.sqlite")).unwrap();
    let value = r#"{"xml":"x","lang":null}"#;
    for resource in [format!("calendar:{}", seeded.series), "calendar:01JZZZZZZZZZZZZZZZZZZZZZZZ".to_string()] {
        conn.execute(
            "INSERT INTO _dav_props (user, resource, name, value, updated_at) VALUES (?1, ?2, '{urn:x}color', ?3, 1)",
            [seeded.ann.as_str(), resource.as_str(), value],
        )
        .unwrap();
    }
    drop(conn);
    assert_eq!(trim(&dav), json!({ "removed": 1, "names": 0 }), "only the key of no row goes");
    assert_eq!(props_rows(&dav, &format!("calendar:{}", seeded.series)), 1);
    assert_eq!(props_rows(&dav, "calendar:01JZZZZZZZZZZZZZZZZZZZZZZZ"), 0);
}

/// A `dav.hooks` entry of `calendar` for fix round 1: it throws on each `beforeDelete`.
const DELETE_HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    if (input.event === 'beforeDelete') throw new Error('the hook fails')\n\
    return { ok: true }\n\
})\n";

/// Spec 9.5 (fix round 1): a DELETE that the rule refuses runs no hook. Bob, a reader of `Home`, gets 403
/// `need-privileges` (not the 500 of the throwing hook); the twin, Ann's DELETE, runs the hook and is 500, and the row
/// stays live.
#[test]
fn a_refused_delete_runs_no_hook() {
    let dav = DavApp::start_edited(
        |app| {
            let path = app.join("packages/calendar/server/index.ts");
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, text + DELETE_HOOK).unwrap();
        },
        &[],
    );
    let seeded = &dav.seeded;
    let answer = dav.client(BOB).send("DELETE", &calendar_path(&seeded.bob, &seeded.home), &[], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    let answer = dav.client(ANN).send("DELETE", &calendar_path(&seeded.ann, &seeded.home), &[], b"");
    assert_eq!(answer.status, 500, "the hook runs for an allowed DELETE: {}", shown(&answer));
    assert_eq!(row(&dav, &seeded.ann, "calendar/calendars", &seeded.home).map(|row| row["deleted_at"].clone()), Some(Value::Null));
}

/// Final review B, I1 (S15, S35): a `calendar-timezone` text goes through the structure check before `calcard` reads it.
/// A VTIMEZONE of Europe/Berlin in a text with nine levels of components (the check permits eight) is refused: MKCALENDAR
/// is 403 `valid-calendar-data` and makes no calendar, PROPPATCH gives the property 400 and keeps the zone, and the
/// `timezone` of a `calendar-query` is 400. The twins with the same zone in a plain text pass.
#[test]
fn a_calendar_timezone_text_is_checked_first() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-dav/tests/fixtures/ical/props/deep-timezone.ics");
    let deep = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));

    let made = mkcalendar(
        &client,
        &format!("/dav/cal/{ann}/calendar/deep-zone/"),
        &format!("<D:displayname>Deep</D:displayname><C:calendar-timezone>{deep}</C:calendar-timezone>"),
    );
    assert_eq!(made.status, 403, "{}", shown(&made));
    assert!(made.xml().contains("valid-calendar-data"), "{}", shown(&made));
    assert!(calendars_named(&dav, "Deep").is_empty());
    let twin = mkcalendar(
        &client,
        &format!("/dav/cal/{ann}/calendar/plain-zone/"),
        &format!("<D:displayname>Plain</D:displayname><C:calendar-timezone>{BERLIN}</C:calendar-timezone>"),
    );
    assert_eq!(twin.status, 201, "{}", shown(&twin));

    let work = calendar_path(ann, &seeded.work);
    let patched = proppatch(&client, &work, &format!("<C:calendar-timezone>{deep}</C:calendar-timezone>"));
    assert_eq!(status_of(&patched.xml(), "C:calendar-timezone"), Some(400), "{}", shown(&patched));
    let patched = proppatch(&client, &work, &format!("<C:calendar-timezone>{BERLIN}</C:calendar-timezone>"));
    assert_eq!(status_of(&patched.xml(), "C:calendar-timezone"), Some(200), "{}", shown(&patched));

    let query = |zone: &str| {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query {NAMESPACES}><D:prop><D:getetag/></D:prop><C:filter><C:comp-filter name="VCALENDAR"/></C:filter><C:timezone>{zone}</C:timezone></C:calendar-query>"#
        );
        client.send("REPORT", &work, &[("Content-Type", "application/xml"), ("Depth", "1")], body.as_bytes())
    };
    let refused = query(&deep);
    assert_eq!(refused.status, 400, "{}", shown(&refused));
    let served = query(BERLIN);
    assert_eq!(served.status, 207, "{}", shown(&served));
}
