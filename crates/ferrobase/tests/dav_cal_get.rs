//! GET of calendar objects: the raw text, a text built from the index and a merge of web edits (plan dav-3, Task 6, W3-W6,
//! W8, W9 and the carried items; DAV spec sections 9.5, 16.2, 16.3 and 16.4; plan rulings 7, 8, 17, P3, P7). Each `.ics`
//! input is a file in `crates/ferrobase-pkg-dav/tests/fixtures/ical/put/`.
//!
//! Test rules: no sleep, no poll, no time bound. No password and no `Authorization` header goes into a failure message:
//! each assert names a status, a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeSet;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_pkg_dav::object::etag::etag_of;
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const CARL: &str = "carl@example.test";

/// The bytes of the fixture `name` of the PUT tests.
fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-pkg-dav/tests/fixtures/ical/put").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of the object `name` in the calendar `calendar` of the home of `user`.
fn object(user: &str, calendar: &str, name: &str) -> String {
    format!("/dav/cal/{user}/calendar/{calendar}/{name}")
}

/// The path of the calendar `calendar` of the home of `user`.
fn calendar(user: &str, calendar: &str) -> String {
    format!("/dav/cal/{user}/calendar/{calendar}/")
}

/// A `PUT` of `body` as `text/calendar` with the more headers `headers`.
fn put(client: &DavClient, path: &str, body: &[u8], headers: &[(&str, &str)]) -> DavAnswer {
    let mut all = vec![("Content-Type", "text/calendar; charset=utf-8")];
    all.extend_from_slice(headers);
    client.send("PUT", path, &all, body)
}

/// A `GET` of `path`.
fn get(client: &DavClient, path: &str) -> DavAnswer {
    client.send("GET", path, &[], b"")
}

/// The body of an answer as text.
fn body(answer: &DavAnswer) -> String {
    String::from_utf8(answer.body.clone()).unwrap_or_else(|e| panic!("the body is not UTF-8: {e}"))
}

/// The content lines of a text, unfolded (RFC 5545 section 3.1).
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // A stored text can end its lines with bare LF (the fixtures do): GET gives it with the same endings.
    for line in text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).filter(|line| !line.is_empty()) {
        match (line.strip_prefix(' '), out.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// The event of the calendar `calendar` whose `dav_name` is `name`, as `user` reads it.
fn event_named(dav: &DavApp, user: &str, calendar: &str, name: &str) -> Option<Value> {
    dav.sync_rows(user, "calendar/events").into_iter().find(|row| row["calendar"] == calendar && row["dav_name"] == name)
}

/// The event `id`, as `user` reads it.
fn event(dav: &DavApp, user: &str, id: &str) -> Option<Value> {
    dav.sync_rows(user, "calendar/events").into_iter().find(|row| row["id"] == id)
}

/// A web write of `ops` by `user`, which must pass.
fn web_write(dav: &DavApp, user: &str, ops: Value) {
    let answer = dav.sync_write(user, ops);
    assert!(answer["error"].is_null(), "the web write failed: {answer}");
}

/// A web update of the event `id` by `user` with `set`.
fn web_update(dav: &DavApp, user: &str, id: &str, set: Value) {
    web_write(dav, user, json!([{ "op": "update", "collection": "calendar/events", "id": id, "set": set }]));
}

/// The text of the file `path` of `app` with `text` added to its end.
fn append_to(app: &Path, path: &str, text: &str) {
    let file = app.join(path);
    let old = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, old + text).unwrap();
}

/// A `PROPFIND` of `path` with `depth` and the inner XML `props` of `D:prop`.
fn propfind(client: &DavClient, path: &str, depth: &str, props: &str) -> DavAnswer {
    let body = format!(r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop>{props}</D:prop></D:propfind>"#);
    client.send("PROPFIND", path, &[("Content-Type", "application/xml"), ("Depth", depth)], body.as_bytes())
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

/// The inner XML of the first element `tag` (a prefixed name) of `xml`.
fn inner<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    xml.split(&format!("<{tag}>")).nth(1)?.split(&format!("</{tag}>")).next()
}

/// The text of the first `D:getetag` of `xml`, with its escaped quotes read back.
fn etag_in(xml: &str) -> Option<String> {
    inner(xml, "D:getetag").map(|text| text.replace("&quot;", "\""))
}

/// W3 (spec 16.3; ruling 7; Review Focus 2): after Ann's web write of `title` and `start`, GET gives the merged text:
/// SUMMARY and DTSTART changed, VALARM and the attendees kept, with a new ETag that is the hash of the answer. A second
/// GET gives the same bytes. The row's `ics` and `ics_mark` are unchanged: a read writes nothing. Before the web write,
/// GET gives the stored bytes with the ETag of the PUT.
#[test]
fn a_web_edit_shows_in_the_next_get() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "new.ics");
    let bytes = fixture("u01-new.ics");
    let answer = put(&client, &path, &bytes, &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let first = get(&client, &path);
    assert_eq!(first.status, 200, "{}", shown(&first));
    assert_eq!(first.body, bytes, "the stored bytes");
    assert_eq!(first.header("etag"), Some(etag_of(&bytes).as_str()));

    let row = event_named(&dav, ann, &seeded.work, "new.ics").unwrap_or_else(|| panic!("no row"));
    let id = row["id"].as_str().unwrap_or_default().to_string();
    let start = row["start"].as_i64().unwrap_or_else(|| panic!("no start: {row}"));
    web_update(&dav, ann, &id, json!({ "title": "Changed on the web", "start": start - 1_800_000 }));

    let merged = get(&client, &path);
    assert_eq!(merged.status, 200, "{}", shown(&merged));
    let text = lines(&body(&merged));
    for line in ["SUMMARY:Changed on the web", "DTSTART;TZID=Europe/Berlin:20260715T133000", "BEGIN:VALARM", "TRIGGER:-PT15M"] {
        assert!(text.iter().any(|have| have == line), "{line}: {text:?}");
    }
    for gone in ["SUMMARY:Planning", "DTSTART;TZID=Europe/Berlin:20260715T140000"] {
        assert!(!text.iter().any(|have| have == gone), "{gone}: {text:?}");
    }
    assert_eq!(text.iter().filter(|line| line.starts_with("ATTENDEE")).count(), 2, "{text:?}");
    assert!(text.iter().any(|line| line == "X-FERROBASE-TEST:kept as sent"), "{text:?}");
    let etag = merged.header("etag").unwrap_or_default().to_string();
    assert_eq!(etag, etag_of(&merged.body), "the ETag is the hash of the merged text");
    assert_ne!(Some(etag.as_str()), first.header("etag"), "a new ETag");
    let again = get(&client, &path);
    assert_eq!((again.body.clone(), again.header("etag")), (merged.body.clone(), Some(etag.as_str())), "the same bytes");
    let after = event(&dav, ann, &id).unwrap_or_else(|| panic!("no row"));
    assert_eq!(after["ics"], json!(String::from_utf8(bytes).unwrap_or_default()), "a read writes nothing");
    assert!(row["ics_mark"].as_str().is_some_and(|mark| !mark.is_empty()), "the PUT wrote a mark: {row}");
    assert_eq!(after["ics_mark"], row["ics_mark"], "a read writes no mark");
}

/// W4 (spec 16.1 step 4, 16.4; Review Focus 2): after a web edit, a PUT with the ETag of the stored text is 412 and
/// changes nothing; a PUT with the ETag of the merged text stores the client's text byte for byte, and GET gives it
/// again.
#[test]
fn a_put_with_the_old_etag_after_a_web_edit_is_412() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "new.ics");
    let bytes = fixture("u01-new.ics");
    let old = put(&client, &path, &bytes, &[]).header("etag").unwrap_or_default().to_string();
    let row = event_named(&dav, ann, &seeded.work, "new.ics").unwrap_or_else(|| panic!("no row"));
    let id = row["id"].as_str().unwrap_or_default().to_string();
    web_update(&dav, ann, &id, json!({ "title": "Changed on the web" }));
    let changed = fixture("u03-changed.ics");
    let answer = put(&client, &path, &changed, &[("If-Match", &old)]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    assert_eq!(event(&dav, ann, &id).map(|row| row["title"].clone()), Some(json!("Changed on the web")), "nothing changed");
    let new = get(&client, &path).header("etag").unwrap_or_default().to_string();
    assert_ne!(new, old);
    let answer = put(&client, &path, &changed, &[("If-Match", &new)]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(answer.header("etag"), Some(etag_of(&changed).as_str()));
    let stored = event(&dav, ann, &id).unwrap_or_else(|| panic!("no row"));
    assert_eq!(stored["ics"], json!(String::from_utf8(changed.clone()).unwrap_or_default()), "byte for byte");
    assert_eq!(get(&client, &path).body, changed);
}

/// The `dav.hooks` entry of the copy of W5: the `read` hook changes `summary` of the row titled `Private`, throws for
/// the row titled `Throws`, and gives a value of a wrong type for the row titled `Wrong type`.
const READ_HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    if (input.event !== 'read') return { ok: true }\n\
    if (input.row?.title === 'Throws') throw new Error('the hook fails')\n\
    if (input.row?.title === 'Wrong type') return { ok: true, index: { start: 'soon' } }\n\
    if (input.row?.title === 'Private') return { ok: true, index: { summary: 'Busy' } }\n\
    return { ok: true }\n\
})\n";

/// A new web event of `calendar` with the test id of `key` and the title `title`.
fn web_event(calendar: &str, key: &str, title: &str) -> Value {
    json!({
        "id": test_id(key), "calendar": calendar, "ical_uid": format!("{key}@example.test"), "kind": "VEVENT",
        "title": title, "start": 1_784_116_800_000_i64, "ends": 1_784_120_400_000_i64, "all_day": false,
        "timezone": "Europe/Berlin",
    })
}

/// W5 (spec 9.5, 10.1, 16.2; rulings 8, 17; S8, S33): a row that a web write made with no `ics` is listed as
/// `<id>.ics`, and GET gives the text built from its index, with its `DTSTAMP` from the `updated` column; a second GET
/// gives the same bytes. The `read` hook changes the built SUMMARY to `Busy`. A hook that throws, and a hook whose
/// `index` value has a wrong type, give 500 with an error id and no text.
#[test]
fn a_web_made_row_is_built() {
    let dav = DavApp::start_edited(|app| append_to(app, "packages/calendar/server/index.ts", READ_HOOK), &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let rows: Vec<Value> = [("w5-lunch", "Lunch"), ("w5-private", "Private"), ("w5-throws", "Throws"), ("w5-wrong", "Wrong type")]
        .iter()
        .map(|(key, title)| web_event(&seeded.work, key, title))
        .collect();
    let inserts: Vec<Value> = rows.iter().map(|row| json!({ "op": "insert", "collection": "calendar/events", "row": row })).collect();
    web_write(&dav, ann, Value::Array(inserts));
    let id = test_id("w5-lunch");
    let name = format!("{id}.ics");

    let listing = propfind(&client, &calendar(ann, &seeded.work), "1", "<D:getetag/>");
    assert_eq!(listing.status, 207, "{}", shown(&listing));
    let href = object(ann, &seeded.work, &name);
    let listed = hrefs(&listing.xml());
    assert!(listed.contains(&href) && listed.contains(&object(ann, &seeded.work, "work-series.ics")), "{listed:?}");

    let answer = get(&client, &href);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let text = lines(&body(&answer));
    let updated = event(&dav, ann, &id).and_then(|row| row["updated"].as_i64()).unwrap_or_else(|| panic!("no updated"));
    let stamp = time::OffsetDateTime::from_unix_timestamp(updated / 1000).unwrap_or_else(|e| panic!("{e}"));
    let stamp = format!(
        "DTSTAMP:{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second()
    );
    for line in [
        "BEGIN:VEVENT",
        "UID:w5-lunch@example.test",
        stamp.as_str(),
        "DTSTART;TZID=Europe/Berlin:20260715T140000",
        "DTEND;TZID=Europe/Berlin:20260715T150000",
        "SUMMARY:Lunch",
        "PRODID:-//Ferrobase//DAV 1//EN",
    ] {
        assert!(text.iter().any(|have| have == line), "{line}: {text:?}");
    }
    assert_eq!(answer.header("etag"), Some(etag_of(&answer.body).as_str()));
    assert_eq!(response_of(&listing.xml(), &href).and_then(etag_in).as_deref(), answer.header("etag"), "the listed ETag");
    assert_eq!(get(&client, &href).body, answer.body, "the build is fixed");

    let private = get(&client, &object(ann, &seeded.work, &format!("{}.ics", test_id("w5-private"))));
    assert_eq!(private.status, 200, "{}", shown(&private));
    let text = lines(&body(&private));
    assert!(text.iter().any(|line| line == "SUMMARY:Busy") && !text.iter().any(|line| line == "SUMMARY:Private"), "{text:?}");

    for key in ["w5-throws", "w5-wrong"] {
        let failed = get(&client, &object(ann, &seeded.work, &format!("{}.ics", test_id(key))));
        assert_eq!(failed.status, 500, "{key}: {}", shown(&failed));
        let xml = failed.xml();
        assert!(xml.contains("dav_hook_failed") && inner(&xml, "F:error-id").is_some_and(|id| !id.is_empty()), "{key}: {xml}");
        assert!(!xml.contains("VCALENDAR"), "{key}: no text: {xml}");
    }
}

/// Fix round 1 (I2): a write with no condition that compares a tag does not make the text of the row, so a failing
/// `read` hook does not block it: an unconditional PUT and DELETE of a web row whose hook throws succeed. The twin: a PUT
/// with `If-Match` on such a row needs its ETag and is 500 with an error id.
#[test]
fn an_unconditional_write_does_not_need_the_text() {
    let dav = DavApp::start_edited(|app| append_to(app, "packages/calendar/server/index.ts", READ_HOOK), &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let rows = [web_event(&seeded.work, "w5-throws", "Throws"), web_event(&seeded.work, "w5-throws-2", "Throws")];
    let inserts: Vec<Value> = rows.iter().map(|row| json!({ "op": "insert", "collection": "calendar/events", "row": row })).collect();
    web_write(&dav, ann, Value::Array(inserts));
    let path = object(ann, &seeded.work, &format!("{}.ics", test_id("w5-throws")));
    let text = String::from_utf8(fixture("u01-new.ics")).unwrap_or_default().replace("u1-new@example.test", "w5-throws@example.test");

    let conditional = put(&client, &path, text.as_bytes(), &[("If-Match", "\"0123\"")]);
    assert_eq!(conditional.status, 500, "{}", shown(&conditional));
    assert!(inner(&conditional.xml(), "F:error-id").is_some_and(|id| !id.is_empty()), "{}", shown(&conditional));

    let unconditional = put(&client, &path, text.as_bytes(), &[]);
    assert_eq!(unconditional.status, 204, "{}", shown(&unconditional));
    assert_eq!(get(&client, &path).body, text.as_bytes(), "the client's text is stored");

    let other = object(ann, &seeded.work, &format!("{}.ics", test_id("w5-throws-2")));
    let deleted = client.send("DELETE", &other, &[], b"");
    assert_eq!(deleted.status, 204, "{}", shown(&deleted));
    assert_eq!(get(&client, &other).status, 404);
}

/// A text of `index` of about 9.7 MB (below `maxObjectBytes`): eight of them are more than one page of a read (64 MiB).
fn large_text(index: usize) -> Vec<u8> {
    let mut text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Ferrobase//test//EN\r\nBEGIN:VEVENT\r\nUID:large-{index}@example.test\r\n\
         DTSTAMP:20260101T000000Z\r\nDTSTART:20260715T120000Z\r\nDTEND:20260715T130000Z\r\nSUMMARY:Large {index}\r\n"
    );
    // Long lines: a text has at most 100,000 properties (ruling P8).
    let pad = format!("X-PAD:{}\r\n", "a".repeat(4_000));
    for _ in 0..2_400 {
        text.push_str(&pad);
    }
    text.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    text.into_bytes()
}

/// Fix round 1 (C1; P7): a Depth 1 PROPFIND of a calendar whose texts add up to more than one page of bytes lists each
/// object with the ETag of its text. The listing keeps no texts: each `getetag` reads its row again, alone (review
/// note: `caldav::home::objects_in` takes the text column out of each page).
#[test]
fn a_listing_of_more_than_one_page_of_bytes_has_each_etag() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let mut want = Vec::new();
    for index in 0..8 {
        let path = object(ann, &seeded.home, &format!("large-{index}.ics"));
        let text = large_text(index);
        let answer = put(&client, &path, &text, &[]);
        assert_eq!(answer.status, 201, "{index}: {}", shown(&answer));
        want.push((path, etag_of(&text)));
    }
    let listing = propfind(&client, &calendar(ann, &seeded.home), "1", "<D:getetag/>");
    assert_eq!(listing.status, 207, "{}", listing.status);
    let xml = listing.xml();
    for (path, etag) in &want {
        assert_eq!(response_of(&xml, path).and_then(etag_in).as_deref(), Some(etag.as_str()), "{path}");
    }
}

/// W6 (S3): Carl, who cannot read `Work`, gets 404 for its series at Ann's path, at his own path, and by its row id; the
/// body is the body of a missing object and of a soft-deleted one. The twin: Ann reads it (200).
#[test]
fn a_hidden_object_is_404() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, carl) = (&seeded.ann, &seeded.carl);
    let (ann_client, carl_client) = (dav.client(ANN), dav.client(CARL));
    assert_eq!(get(&ann_client, &object(ann, &seeded.work, "work-series.ics")).status, 200, "the twin");
    let missing = get(&ann_client, &object(ann, &seeded.work, "none.ics"));
    assert_eq!(missing.status, 404, "{}", shown(&missing));
    web_update(&dav, ann, &seeded.allday, json!({ "deleted_at": 1_767_225_600_000_i64 }));
    let deleted = get(&ann_client, &object(ann, &seeded.work, "work-allday.ics"));
    assert_eq!((deleted.status, deleted.body.clone()), (404, missing.body.clone()), "soft-deleted");
    for path in [
        object(ann, &seeded.work, "work-series.ics"),
        object(carl, &seeded.work, "work-series.ics"),
        object(carl, &seeded.work, &format!("{}.ics", seeded.series)),
        object(ann, &seeded.work, &format!("{}.ics", seeded.series)),
    ] {
        let answer = get(&carl_client, &path);
        assert_eq!((answer.status, answer.body.clone()), (404, missing.body.clone()), "{path}: {}", shown(&answer));
        assert_eq!(carl_client.send("HEAD", &path, &[], b"").status, 404, "{path}");
    }
}

/// W8 (P3): the seeded series has an empty mark. GET gives its stored bytes (the merge finds no changed value); after a
/// web edit of its title, GET gives the new SUMMARY of the master, and the overrides keep theirs.
#[test]
fn a_seeded_row_with_an_empty_mark_shows_a_web_edit() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "work-series.ics");
    let row = event(&dav, ann, &seeded.series).unwrap_or_else(|| panic!("no series"));
    assert_eq!(row["ics_mark"], json!(""), "the seed leaves the mark empty");
    let before = get(&client, &path);
    assert_eq!(before.status, 200, "{}", shown(&before));
    assert_eq!(Some(body(&before).as_str()), row["ics"].as_str(), "the stored bytes");
    web_update(&dav, ann, &seeded.series, json!({ "title": "Weekly sync" }));
    let text = lines(&body(&get(&client, &path)));
    let summaries: Vec<&String> = text.iter().filter(|line| line.starts_with("SUMMARY")).collect();
    assert_eq!(summaries, ["SUMMARY:Weekly sync", "SUMMARY:Team meeting", "SUMMARY:Team meeting"], "{text:?}");
}

/// W9 (S13): GET and HEAD of an object have `text/calendar`, `nosniff` and the CSP of a file GET; HEAD has the length of
/// the GET body and no body. The `Allow` header of an object lists GET and HEAD.
#[test]
fn get_has_the_headers() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "work-todo.ics");
    let answer = get(&client, &path);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let head = client.send("HEAD", &path, &[], b"");
    for (what, answer) in [("GET", &answer), ("HEAD", &head)] {
        assert_eq!(answer.status, 200, "{what}: {}", shown(answer));
        assert_eq!(answer.header("content-type"), Some("text/calendar; charset=utf-8"), "{what}");
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"), "{what}");
        assert_eq!(answer.header("content-security-policy"), Some("sandbox; default-src 'none'"), "{what}");
    }
    assert_eq!(answer.header("etag"), Some(etag_of(&answer.body).as_str()));
    assert!(head.body.is_empty(), "HEAD has no body");
    assert_eq!(head.header("content-length"), Some(answer.body.len().to_string().as_str()));
    assert_eq!(head.header("etag"), answer.header("etag"));
    let allow = client.send("OPTIONS", &path, &[], b"").header("Allow").unwrap_or_default().to_string();
    let methods: BTreeSet<&str> = allow.split(',').map(str::trim).collect();
    assert!(methods.contains("GET") && methods.contains("HEAD"), "{allow}");
}

/// S32: a stored text that no longer parses (a web write of `ics`) is given as stored, also after a web edit of a mapped
/// value.
#[test]
fn a_stored_text_that_does_not_parse_is_given_as_stored() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let broken = "BEGIN:VCALENDAR\r\nthis is no calendar\r\n";
    web_update(&dav, ann, &seeded.allday, json!({ "ics": broken, "title": "Changed on the web" }));
    let answer = get(&client, &object(ann, &seeded.work, "work-allday.ics"));
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    assert_eq!(body(&answer), broken);
    assert_eq!(answer.header("etag"), Some(etag_of(broken.as_bytes()).as_str()));
}

/// Carried from Task 5: a COPY of a row that the web app made (no stored text) copies its built text: the copy stores
/// the built bytes, and GET of the copy gives them.
#[test]
fn a_copy_of_a_web_made_row_copies_the_built_text() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let row = web_event(&seeded.work, "copy-web", "Lunch");
    web_write(&dav, ann, json!([{ "op": "insert", "collection": "calendar/events", "row": row }]));
    let source = object(ann, &seeded.work, &format!("{}.ics", test_id("copy-web")));
    let built = get(&client, &source);
    assert_eq!(built.status, 200, "{}", shown(&built));
    let target = object(ann, &seeded.home, "copied.ics");
    let answer = client.send("COPY", &source, &[("Destination", &target)], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let copy = event_named(&dav, ann, &seeded.home, "copied.ics").unwrap_or_else(|| panic!("no copy"));
    assert_eq!(copy["ics"], json!(body(&built)), "the copy stores the built text");
    assert_eq!(get(&client, &target).body, built.body);
}

/// Carried from Task 5: a calendar object has its live properties: `getetag` (the ETag of GET), `getcontenttype`,
/// `getcontentlength`, `resourcetype`, `supportedlock` and `lockdiscovery`. A lock of Bob on his object shows in Ann's
/// `lockdiscovery` of it (she is a writer of his calendar) with no token and no owner; Bob's shows his token.
#[test]
fn an_object_has_its_live_properties() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let path = object(ann, &seeded.work, "work-allday.ics");
    let props = "<D:getetag/><D:getcontenttype/><D:getcontentlength/><D:resourcetype/><D:supportedlock/><D:lockdiscovery/>";
    let answer = propfind(&ann_client, &path, "0", props);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let got = get(&ann_client, &path);
    assert_eq!(etag_in(&xml).as_deref(), got.header("etag"), "{xml}");
    assert_eq!(inner(&xml, "D:getcontenttype"), Some("text/calendar; charset=utf-8"), "{xml}");
    assert_eq!(inner(&xml, "D:getcontentlength"), Some(got.body.len().to_string().as_str()), "{xml}");
    assert_eq!(inner(&xml, "D:resourcetype"), Some(""), "an object is not a collection: {xml}");
    assert!(xml.contains("<D:lockentry>") && xml.contains("<D:lockdiscovery/>"), "{xml}");
    assert!(!xml.contains("HTTP/1.1 404"), "each property is there: {xml}");

    let bobs = object(bob, &seeded.bob_cal, "bob-event.ics");
    let body = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:exclusive/></D:lockscope>\
                <D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:bob@example.test</D:href></D:owner></D:lockinfo>";
    let locked = bob_client.send("LOCK", &bobs, &[("Content-Type", "application/xml; charset=utf-8")], body.as_bytes());
    assert_eq!(locked.status, 200, "{}", shown(&locked));
    let own = propfind(&bob_client, &bobs, "0", "<D:lockdiscovery/>").xml();
    assert!(own.contains("<D:activelock>") && own.contains("<D:locktoken>") && own.contains("mailto:bob@example.test"), "{own}");
    let other = propfind(&ann_client, &object(ann, &seeded.bob_cal, "bob-event.ics"), "0", "<D:lockdiscovery/>").xml();
    assert!(other.contains("<D:activelock>"), "{other}");
    assert!(!other.contains("<D:locktoken>") && !other.contains("mailto:bob@example.test"), "{other}");
}
