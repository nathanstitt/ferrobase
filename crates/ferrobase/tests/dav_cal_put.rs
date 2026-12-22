//! PUT, DELETE, COPY and MOVE of calendar objects (plan dav-3, Task 5, U1-U8; DAV spec sections 9.5, 14.4, 16.1 and
//! 16.4; plan rulings 9, 13, P4, P7, P8, P9). Each `.ics` input is a file in
//! `crates/ferrobase-pkg-dav/tests/fixtures/ical/put/`.
//!
//! Test rules: no sleep, no poll, no time bound. No password and no `Authorization` header goes into a failure message:
//! each assert names a status, a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeMap;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient, hide_titled};
use ferrobase_pkg_dav::object::IndexValues;
use ferrobase_pkg_dav::object::etag::etag_of;
use ferrobase_pkg_dav::object::mark::mark_of;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The client segment of K3 (a UUID, as Apple makes it).
const SEGMENT: &str = "9F3B1C2A-0000-4000-8000-000000000001";

/// The spec key and the column of each index column of the example entry.
const COLUMNS: [(&str, &str); 15] = [
    ("uid", "ical_uid"),
    ("component", "kind"),
    ("summary", "title"),
    ("description", "description"),
    ("location", "location"),
    ("start", "start"),
    ("end", "ends"),
    ("allDay", "all_day"),
    ("tz", "timezone"),
    ("rrule", "recurrence"),
    ("recurrenceEnd", "recurrence_end"),
    ("status", "status"),
    ("due", "due"),
    ("transp", "busy_status"),
    ("organizer", "organizer_email"),
];

/// The bytes of the fixture `name`.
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

/// A `PUT` of `body` as `text/calendar` with the more headers `headers`.
fn put(client: &DavClient, path: &str, body: &[u8], headers: &[(&str, &str)]) -> DavAnswer {
    let mut all = vec![("Content-Type", "text/calendar; charset=utf-8")];
    all.extend_from_slice(headers);
    client.send("PUT", path, &all, body)
}

/// The events that a sync read of `user` gives (also the soft-deleted ones).
fn events(dav: &DavApp, user: &str) -> Vec<Value> {
    dav.sync_rows(user, "calendar/events")
}

/// The event of the calendar `calendar` whose `dav_name` is `name`, as `user` reads it.
fn event_named(dav: &DavApp, user: &str, calendar: &str, name: &str) -> Option<Value> {
    events(dav, user).into_iter().find(|row| row["calendar"] == calendar && row["dav_name"] == name)
}

/// The event `id`, as `user` reads it.
fn event(dav: &DavApp, user: &str, id: &str) -> Option<Value> {
    events(dav, user).into_iter().find(|row| row["id"] == id)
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

/// `text` added to the end of the file `path` of `app`.
fn append_to(app: &Path, path: &str, text: &str) {
    let file = app.join(path);
    let old = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, old + text).unwrap();
}

/// A `MKCALENDAR` of `path` with the display name `name`.
fn mkcalendar(client: &DavClient, path: &str, name: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:displayname>{name}</D:displayname></D:prop></D:set></C:mkcalendar>"#
    );
    client.send("MKCALENDAR", path, &[("Content-Type", "application/xml")], body.as_bytes())
}

/// U1 (spec 16.1): Ann's PUT of a new text to Work is 201 with the ETag of the bytes. The row holds the bytes, the name,
/// each index column and the mark of the index values. A PUT below the client segment of a calendar that MKCALENDAR
/// made goes into that calendar.
#[test]
fn put_stores_the_bytes_and_the_index() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let bytes = fixture("u01-new.ics");
    let answer = put(&client, &object(ann, &seeded.work, "new.ics"), &bytes, &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert_eq!(answer.header("etag"), Some(etag_of(&bytes).as_str()));
    let row = event_named(&dav, ann, &seeded.work, "new.ics").unwrap_or_else(|| panic!("no row"));
    assert_eq!(row["ics"], json!(String::from_utf8(bytes.clone()).unwrap()));
    let expected: Value = serde_json::from_slice(&fixture("u01-new.json")).unwrap();
    let mut values = BTreeMap::new();
    for (key, column) in COLUMNS {
        assert_eq!(row[column], expected[key], "the column {column}");
        values.insert(key, expected[key].clone());
    }
    let keys: Vec<&'static str> = COLUMNS.iter().map(|(key, _)| *key).collect();
    assert_eq!(row["ics_mark"], json!(mark_of(&IndexValues(values), &keys)));

    let segment = format!("/dav/cal/{ann}/calendar/{SEGMENT}/");
    let answer = mkcalendar(&client, &segment, "Client");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let calendar = dav
        .sync_rows(ann, "calendar/calendars")
        .into_iter()
        .find(|row| row["name"] == "Client")
        .and_then(|row| row["id"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("no calendar Client"));
    let answer = put(&client, &format!("{segment}below.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert!(event_named(&dav, ann, &calendar, "below.ics").is_some(), "the row is in the calendar of the segment");
}

/// U2 (spec 14.4; P8, P9; S14, S15): each precondition and each limit of the structure check refuses with its status
/// and its element, and no row is made. The twin, a text in each limit (a COUNT of `maxSeriesInstances`), passes.
#[test]
fn each_precondition_refuses_and_writes_nothing() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "u2.ics");
    let cases: [(&str, u16, &str); 14] = [
        ("u02-zone-date.ics", 400, "valid-calendar-data"),
        ("u02-two-uids.ics", 400, "valid-calendar-object-resource"),
        ("u02-method.ics", 400, "valid-calendar-object-resource"),
        ("u02-two-kinds.ics", 400, "valid-calendar-object-resource"),
        ("u02-journal.ics", 403, "supported-calendar-component"),
        ("u02-unknown-tzid.ics", 400, "valid-calendar-data"),
        ("u02-before-1900.ics", 403, "min-date-time"),
        ("u02-after-2100.ics", 403, "max-date-time"),
        ("u02-count.ics", 403, "max-instances"),
        ("u02-bad-date.ics", 400, "valid-calendar-data"),
        ("u02-cut.ics", 400, "valid-calendar-data"),
        ("u02-wrong-end.ics", 400, "valid-calendar-data"),
        ("u02-byday-xx.ics", 400, "valid-calendar-data"),
        ("u02-rule-number.ics", 400, "valid-calendar-data"),
    ];
    // Each case is judged, and the assert names each wrong one: one run shows each precondition.
    let mut wrong = Vec::new();
    let mut judge = |case: &str, answer: DavAnswer, status: u16, element: &str| {
        if answer.status != status || !answer.xml().contains(&format!(":{element}")) {
            wrong.push(format!("{case}: {}", shown(&answer)));
        }
    };
    for (name, status, element) in cases {
        judge(name, put(&client, &path, &fixture(name), &[]), status, element);
    }
    judge("u02-vcard.ics", put(&client, &path, &fixture("u02-vcard.ics"), &[]), 400, "valid-calendar-data");
    let plain = client.send("PUT", &path, &[("Content-Type", "text/plain")], &fixture("u02-pass.ics"));
    judge("text/plain", plain, 415, "supported-calendar-data");
    judge("not UTF-8", put(&client, &path, &[0xff, 0xfe, 0x00], &[]), 400, "valid-calendar-data");
    judge("over maxObjectBytes", put(&client, &path, &vec![b'x'; 10_485_761], &[]), 413, "max-resource-size");
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(event_named(&dav, ann, &seeded.work, "u2.ics").is_none(), "no row is made");

    let answer = put(&client, &path, &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 201, "the twin: {}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.work, "u2.ics").is_some());
}

/// U3 (spec 16.1 step 4): `If-None-Match: *` on an href that exists is 412, an old `If-Match` is 412, and the current
/// `If-Match` is 204 with the ETag of the new bytes. The twin of `If-None-Match: *` is a new href: 201.
#[test]
fn conditional_puts() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "new.ics");
    let first = fixture("u01-new.ics");
    let answer = put(&client, &path, &first, &[("If-None-Match", "*")]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let etag = etag_of(&first);
    let changed = fixture("u03-changed.ics");
    let answer = put(&client, &path, &changed, &[("If-None-Match", "*")]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let answer = put(&client, &path, &changed, &[("If-Match", "\"00000000000000000000000000000000\"")]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    assert_eq!(event_named(&dav, ann, &seeded.work, "new.ics").map(|row| row["title"].clone()), Some(json!("Planning")));
    let answer = put(&client, &path, &changed, &[("If-Match", &etag)]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let new_etag = etag_of(&changed);
    assert_eq!(answer.header("etag"), Some(new_etag.as_str()));
    assert_ne!(new_etag, etag);
    assert_eq!(event_named(&dav, ann, &seeded.work, "new.ics").map(|row| row["title"].clone()), Some(json!("Planning moved")));
    let answer = put(&client, &path, &changed, &[("If-Match", &etag)]);
    assert_eq!(answer.status, 412, "the ETag before the write is old now: {}", shown(&answer));
}

/// U4 (ruling 9; S4, S5): a PUT of a UID that another readable row of the calendar has is 409 `no-uid-conflict` with the
/// href of that row, and no row is made. The twin: a row of that UID that Ann cannot read does not conflict, and a PUT to
/// the name of a row that Ann cannot read is 409 with no href and no value of that row.
#[test]
fn the_uid_conflict_names_the_other_href() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let bytes = fixture("u01-new.ics");
    assert_eq!(put(&client, &object(ann, &seeded.work, "new.ics"), &bytes, &[]).status, 201);
    let answer = put(&client, &object(ann, &seeded.work, "other.ics"), &bytes, &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    let href = format!("<D:href>{}</D:href>", object(ann, &seeded.work, "new.ics"));
    let xml = answer.xml();
    assert!(xml.contains(":no-uid-conflict>") && xml.contains(&href), "{xml}");
    assert!(event_named(&dav, ann, &seeded.work, "other.ics").is_none());

    let dav = DavApp::start_edited(hide_titled, &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let answer = put(&client, &object(ann, &seeded.work, "hidden.ics"), &fixture("u04-hidden.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = put(&client, &object(ann, &seeded.work, "new.ics"), &bytes, &[]);
    assert_eq!(answer.status, 201, "a hidden row of the UID does not conflict: {}", shown(&answer));
    let answer = put(&client, &object(ann, &seeded.work, "hidden.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(!xml.contains("href") && !xml.contains("Hidden") && !xml.contains("u1-new"), "{xml}");
}

/// The `dav.hooks` entry of the copy of U5.
const WRITE_HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    if (input.event === 'beforeDelete') throw new Error('the hook fails')\n\
    if (input.event !== 'beforeWrite') return { ok: true }\n\
    if (input.index?.summary === 'The twin that passes') throw new Error('the hook fails')\n\
    if (input.index?.summary === 'quota') return { refuse: { status: 507, reason: 'over quota' } }\n\
    if (input.index?.summary === 'mapped') return { ok: true, set: { title: 'x' } }\n\
    return { ok: true, set: { color_hint: 'x' } }\n\
})\n";

/// U5 (spec 9.5): the `set` of a `beforeWrite` hook adds a column that the entry does not map; a refusal with 507 is 507
/// `dav_hook_refused`; a `set` of a mapped column is a failed hook (500). No refused write makes a row. A write that the
/// rule refuses runs no hook: Bob's PUT to Home and his DELETE in Home are 403 `need-privileges`, not the 500 of the
/// throwing hook; the twins, Ann's PUT of the same text and her DELETE, run the hook (500) and change nothing.
#[test]
fn hooks_add_columns_and_refuse() {
    let dav = DavApp::start_edited(
        |app| {
            replace_in(
                app,
                "packages/calendar/schema.ts",
                "        updated: date(),\n",
                "        updated: date(),\n        color_hint: text(),\n",
            );
            replace_in(
                app,
                "packages/calendar/migrations/0001_init.sql",
                "ON DELETE CASCADE,\n    \"dav_name\" TEXT,",
                "ON DELETE CASCADE,\n    \"color_hint\" TEXT,\n    \"dav_name\" TEXT,",
            );
            append_to(app, "packages/calendar/server/index.ts", WRITE_HOOK);
        },
        &[],
    );
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let answer = put(&client, &object(ann, &seeded.work, "new.ics"), &fixture("u01-new.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert_eq!(event_named(&dav, ann, &seeded.work, "new.ics").map(|row| row["color_hint"].clone()), Some(json!("x")));
    let answer = put(&client, &object(ann, &seeded.work, "quota.ics"), &fixture("u05-quota.ics"), &[]);
    assert_eq!(answer.status, 507, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_hook_refused"), "{}", shown(&answer));
    let answer = put(&client, &object(ann, &seeded.work, "mapped.ics"), &fixture("u05-mapped.ics"), &[]);
    assert_eq!(answer.status, 500, "{}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.work, "quota.ics").is_none() && event_named(&dav, ann, &seeded.work, "mapped.ics").is_none());

    let bob = dav.client(BOB);
    let answer = put(&bob, &object(&seeded.bob, &seeded.home, "b.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    let answer = put(&client, &object(ann, &seeded.home, "b.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 500, "the hook runs for an allowed PUT: {}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.home, "b.ics").is_none());
    let answer = bob.send("DELETE", &object(&seeded.bob, &seeded.home, "home-dst-series.ics"), &[], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    let answer = client.send("DELETE", &object(ann, &seeded.home, "home-dst-series.ics"), &[], b"");
    assert_eq!(answer.status, 500, "the hook runs for an allowed DELETE: {}", shown(&answer));
    assert_eq!(event(&dav, ann, &seeded.dst_series).map(|row| row["deleted_at"].clone()), Some(Value::Null));
}

/// U6 (S4; Review Focus 3): Bob, a reader of Home, cannot PUT to it, DELETE in it, or MOVE or COPY an event into it (403
/// `need-privileges`, no change).
/// The twins: Bob's PUT to his own calendar and Ann's PUT to Bob's calendar (she is a writer member) pass.
#[test]
fn a_reader_cannot_write() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let bob_client = dav.client(BOB);
    let answer = put(&bob_client, &object(bob, &seeded.home, "b.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.home, "b.ics").is_none());
    let answer = bob_client.send("DELETE", &object(bob, &seeded.home, "home-dst-series.ics"), &[], b"");
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    assert_eq!(event(&dav, ann, &seeded.dst_series).map(|row| row["deleted_at"].clone()), Some(Value::Null));
    let into_home = object(bob, &seeded.home, "moved.ics");
    for method in ["MOVE", "COPY"] {
        let answer = bob_client.send(method, &object(bob, &seeded.bob_cal, "bob-event.ics"), &[("Destination", &into_home)], b"");
        assert_eq!(answer.status, 403, "{method}: {}", shown(&answer));
        assert!(answer.xml().contains("need-privileges"), "{method}: {}", shown(&answer));
    }
    assert!(event_named(&dav, ann, &seeded.home, "moved.ics").is_none(), "nothing goes into Home");

    let answer = put(&bob_client, &object(bob, &seeded.bob_cal, "b.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = put(&dav.client(ANN), &object(ann, &seeded.bob_cal, "a.ics"), &fixture("u01-new.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert!(event_named(&dav, bob, &seeded.bob_cal, "a.ics").is_some());
}

/// U7 (spec 16.1; RFC 4918 sections 9.8, 9.9): a DELETE with the current `If-Match` is 204 and the object is gone; a
/// MOVE of an event from Work to Home is 201 and the row is in Home; a COPY into the same calendar is 409
/// `no-uid-conflict`; a MOVE to the file tree is 502.
#[test]
fn delete_move_and_copy() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "new.ics");
    let bytes = fixture("u01-new.ics");
    assert_eq!(put(&client, &path, &bytes, &[]).status, 201);
    let answer = client.send("DELETE", &path, &[("If-Match", "\"00000000000000000000000000000000\"")], b"");
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let answer = client.send("DELETE", &path, &[("If-Match", &etag_of(&bytes))], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = client.send("GET", &path, &[], b"");
    assert_eq!(answer.status, 404, "{}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.work, "new.ics").is_none(), "the name is free");

    let destination = object(ann, &seeded.home, "moved.ics");
    let answer = client.send("MOVE", &object(ann, &seeded.work, "work-series.ics"), &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let moved = event(&dav, ann, &seeded.series).unwrap_or_else(|| panic!("no row"));
    assert_eq!((&moved["calendar"], &moved["dav_name"]), (&json!(seeded.home), &json!("moved.ics")));

    let copy_to = object(ann, &seeded.work, "copy.ics");
    let answer = client.send("COPY", &object(ann, &seeded.work, "work-allday.ics"), &[("Destination", &copy_to)], b"");
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains(":no-uid-conflict>"), "{}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.work, "copy.ics").is_none());
    let copy_to = object(ann, &seeded.home, "copy.ics");
    let answer = client.send("COPY", &object(ann, &seeded.work, "work-allday.ics"), &[("Destination", &copy_to)], b"");
    assert_eq!(answer.status, 201, "the twin, a COPY to another calendar: {}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.home, "copy.ics").is_some());

    let files = format!("/dav/files/{ann}/drive/Documents/x.ics");
    let answer = client.send("MOVE", &object(ann, &seeded.work, "work-todo.ics"), &[("Destination", &files)], b"");
    assert_eq!(answer.status, 502, "{}", shown(&answer));
    assert_eq!(event(&dav, ann, &seeded.todo).map(|row| row["calendar"].clone()), Some(json!(seeded.work)));
}

/// U8 (ruling P4): the name of a soft-deleted row can be used again. A DAV DELETE (the mark and no name) and then a PUT
/// to the same name: 201. A web delete (the mark, the name kept) and then a PUT to that name: 201, and the old row loses
/// its name in the same write.
#[test]
fn a_soft_deleted_href_can_be_used_again() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let path = object(ann, &seeded.work, "work-allday.ics");
    let answer = client.send("DELETE", &path, &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let old = event(&dav, ann, &seeded.allday).unwrap_or_else(|| panic!("the row stays, with the mark"));
    assert!(old["deleted_at"].is_i64() && old["dav_name"].is_null(), "{old}");
    let answer = put(&client, &path, &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));

    let now = 1_784_000_000_000_i64;
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": seeded.series, "set": { "deleted_at": now } }]));
    assert_eq!(event(&dav, ann, &seeded.series).map(|row| row["dav_name"].clone()), Some(json!("work-series.ics")));
    let path = object(ann, &seeded.work, "work-series.ics");
    let answer = put(&client, &path, &fixture("u01-new.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert_eq!(event(&dav, ann, &seeded.series).map(|row| row["dav_name"].clone()), Some(Value::Null));
    assert_eq!(
        event_named(&dav, ann, &seeded.work, "work-series.ics").map(|row| row["ical_uid"].clone()),
        Some(json!("u1-new@example.test"))
    );
}

/// A `method` (COPY or MOVE) of `from` to `to` by `client` with the more headers `headers`.
fn send_to(client: &DavClient, method: &str, from: &str, to: &str, headers: &[(&str, &str)]) -> DavAnswer {
    let mut all = vec![("Destination", to)];
    all.extend_from_slice(headers);
    client.send(method, from, &all, b"")
}

/// The events of `user` whose UID is `uid`.
fn events_of_uid(dav: &DavApp, user: &str, uid: &str) -> Vec<Value> {
    events(dav, user).into_iter().filter(|row| row["ical_uid"] == uid).collect()
}

/// U9 (S4; fix round 1): the refusals of a MOVE and a COPY of an object. `Overwrite: F` onto an object is 412 and
/// changes nothing; the twin `Overwrite: T` is 204 and the replaced row is soft-deleted with no name. A MOVE into a
/// calendar that holds the UID is 409 `no-uid-conflict` with the href of that row; the twin into a calendar with no such
/// UID is 201. A target of another user is 403 `dav_bad_destination`, the source itself 403 `dav_same_target`, a missing
/// calendar 409 `dav_parent_missing`, and a calendar of another entry 502 `dav_cross_entry`.
#[test]
fn move_and_copy_refusals() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let (work_new, home_other) = (object(ann, &seeded.work, "new.ics"), object(ann, &seeded.home, "other.ics"));
    assert_eq!(put(&client, &work_new, &fixture("u01-new.ics"), &[]).status, 201);
    assert_eq!(put(&client, &home_other, &fixture("u07-other.ics"), &[]).status, 201);

    let answer = send_to(&client, "MOVE", &work_new, &home_other, &[("Overwrite", "F")]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let at_other = event_named(&dav, ann, &seeded.home, "other.ics").map(|row| row["ical_uid"].clone());
    assert_eq!(at_other, Some(json!("u7-other@example.test")));
    assert!(event_named(&dav, ann, &seeded.work, "new.ics").is_some());
    let answer = send_to(&client, "MOVE", &work_new, &home_other, &[("Overwrite", "T")]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let at_other = event_named(&dav, ann, &seeded.home, "other.ics").map(|row| row["ical_uid"].clone());
    assert_eq!(at_other, Some(json!("u1-new@example.test")));
    let replaced = events_of_uid(&dav, ann, "u7-other@example.test");
    let [replaced] = &replaced[..] else { panic!("one replaced row: {replaced:?}") };
    assert!(replaced["deleted_at"].is_i64() && replaced["dav_name"].is_null(), "{replaced}");

    assert_eq!(put(&client, &work_new, &fixture("u01-new.ics"), &[]).status, 201);
    let answer = send_to(&client, "MOVE", &home_other, &object(ann, &seeded.work, "c.ics"), &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(xml.contains(":no-uid-conflict>") && xml.contains(&format!("<D:href>{work_new}</D:href>")), "{xml}");
    assert!(event_named(&dav, ann, &seeded.work, "c.ics").is_none());
    let answer = send_to(&client, "MOVE", &home_other, &object(ann, &seeded.bob_cal, "c.ics"), &[]);
    assert_eq!(answer.status, 201, "the twin, a calendar with no such UID: {}", shown(&answer));

    let cases = [
        ("MOVE", object(&seeded.bob, &seeded.bob_cal, "x.ics"), 403, "dav_bad_destination"),
        ("COPY", object(&seeded.bob, &seeded.bob_cal, "x.ics"), 403, "dav_bad_destination"),
        ("MOVE", work_new.clone(), 403, "dav_same_target"),
        ("MOVE", object(ann, "no-such-calendar", "x.ics"), 409, "dav_parent_missing"),
        ("COPY", object(ann, "no-such-calendar", "x.ics"), 409, "dav_parent_missing"),
        ("MOVE", format!("/dav/cal/{ann}/other/segment/x.ics"), 502, "dav_cross_entry"),
        ("COPY", format!("/dav/cal/{ann}/other/segment/x.ics"), 502, "dav_cross_entry"),
    ];
    let mut wrong = Vec::new();
    for (method, to, status, code) in &cases {
        let answer = send_to(&client, method, &work_new, to, &[]);
        if answer.status != *status || !answer.xml().contains(code) {
            wrong.push(format!("{method} {to}: {}", shown(&answer)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(event_named(&dav, ann, &seeded.work, "new.ics").is_some(), "the source stays");
}

/// The `dav.hooks` entry of the copy of U10: it refuses each `beforeDelete`, and a `beforeWrite` to the name
/// `refused.ics`.
const MOVE_HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    if (input.event === 'beforeDelete') return { refuse: { status: 409, reason: 'kept' } }\n\
    if (input.event === 'beforeWrite' && input.set?.dav_name === 'refused.ics') return { refuse: { status: 409, reason: 'no' } }\n\
    return { ok: true }\n\
})\n";

/// U10 (S4; spec 9.5; fix round 1): a MOVE runs `beforeWrite` for its target, and a MOVE or a COPY with `Overwrite: T`
/// runs `beforeDelete` for the replaced row. A refusal of either is 409 `dav_hook_refused` and changes nothing. The twin,
/// a MOVE that both hooks let pass, is 201.
#[test]
fn move_runs_the_hooks_of_the_target_and_the_replaced_row() {
    let dav = DavApp::start_edited(|app| append_to(app, "packages/calendar/server/index.ts", MOVE_HOOK), &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let todo = object(ann, &seeded.work, "work-todo.ics");
    let answer = send_to(&client, "MOVE", &todo, &object(ann, &seeded.home, "refused.ics"), &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_hook_refused"), "{}", shown(&answer));
    let answer = send_to(&client, "MOVE", &todo, &object(ann, &seeded.work, "work-allday.ics"), &[("Overwrite", "T")]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_hook_refused"), "{}", shown(&answer));
    let to_dst = object(ann, &seeded.home, "home-dst-series.ics");
    let answer = send_to(&client, "COPY", &object(ann, &seeded.work, "work-series.ics"), &to_dst, &[("Overwrite", "T")]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_hook_refused"), "{}", shown(&answer));
    let kept = |id: &str| event(&dav, ann, id).map(|row| (row["calendar"].clone(), row["dav_name"].clone(), row["deleted_at"].clone()));
    assert_eq!(kept(&seeded.todo), Some((json!(seeded.work), json!("work-todo.ics"), Value::Null)));
    assert_eq!(kept(&seeded.allday), Some((json!(seeded.work), json!("work-allday.ics"), Value::Null)));
    assert_eq!(kept(&seeded.dst_series), Some((json!(seeded.home), json!("home-dst-series.ics"), Value::Null)));

    let answer = send_to(&client, "MOVE", &todo, &object(ann, &seeded.home, "fine.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    assert_eq!(kept(&seeded.todo), Some((json!(seeded.home), json!("fine.ics"), Value::Null)));
}

/// U11 (spec 14.5; fix round 1): a floating time is in the zone of its calendar. A MOVE from Work (Europe/Berlin) to Home
/// (America/New_York) gives the index of the text in the zone of Home, with its mark. The twin: an event in UTC keeps its
/// start.
#[test]
fn a_move_reindexes_a_floating_time() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let hour = 3_600_000_i64;
    let floating = object(ann, &seeded.work, "floating.ics");
    assert_eq!(put(&client, &floating, &fixture("u07-floating.ics"), &[]).status, 201);
    let row = event_named(&dav, ann, &seeded.work, "floating.ics").unwrap_or_else(|| panic!("no row"));
    assert_eq!((&row["start"], &row["ends"]), (&json!(1_773_129_600_000_i64), &json!(1_773_129_600_000_i64 + hour)));
    let answer = send_to(&client, "MOVE", &floating, &object(ann, &seeded.home, "floating.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let row = event_named(&dav, ann, &seeded.home, "floating.ics").unwrap_or_else(|| panic!("no row"));
    assert_eq!((&row["start"], &row["ends"]), (&json!(1_773_147_600_000_i64), &json!(1_773_147_600_000_i64 + hour)));
    let values: BTreeMap<&'static str, Value> = COLUMNS.iter().map(|(key, column)| (*key, row[*column].clone())).collect();
    let keys: Vec<&'static str> = COLUMNS.iter().map(|(key, _)| *key).collect();
    assert_eq!(row["ics_mark"], json!(mark_of(&IndexValues(values), &keys)), "the mark of the new index");

    let utc = object(ann, &seeded.work, "utc.ics");
    assert_eq!(put(&client, &utc, &fixture("u07-other.ics"), &[]).status, 201);
    let before = event_named(&dav, ann, &seeded.work, "utc.ics").map(|row| row["start"].clone());
    assert_eq!(send_to(&client, "MOVE", &utc, &object(ann, &seeded.home, "utc.ics"), &[]).status, 201);
    assert_eq!(event_named(&dav, ann, &seeded.home, "utc.ics").map(|row| row["start"].clone()), before);
}

/// U12 (spec 14.4; fix round 1): with an entry that serves only VEVENT, a VTODO is 403 `supported-calendar-component`
/// (`dav_unsupported_component`) and makes no row. The twin, a VEVENT, is 201.
#[test]
fn a_component_the_entry_does_not_serve_is_refused() {
    let dav = DavApp::start_edited(
        |app| replace_in(app, "packages/calendar/server/index.ts", "components: ['VEVENT', 'VTODO'],", "components: ['VEVENT'],"),
        &[],
    );
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let answer = put(&client, &object(ann, &seeded.work, "todo.ics"), &fixture("u02-todo.ics"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(xml.contains(":supported-calendar-component") && xml.contains("dav_unsupported_component"), "{xml}");
    assert!(event_named(&dav, ann, &seeded.work, "todo.ics").is_none());
    let answer = put(&client, &object(ann, &seeded.work, "event.ics"), &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
}

/// The path of the calendar `calendar` in the home of `user`.
fn calendar(user: &str, calendar: &str) -> String {
    format!("/dav/cal/{user}/calendar/{calendar}/")
}

/// An exclusive `LOCK` of `path` with the more headers `headers`.
fn lock(client: &DavClient, path: &str, headers: &[(&str, &str)]) -> DavAnswer {
    let body = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:lockinfo xmlns:D=\"DAV:\"><D:lockscope><D:exclusive/></D:lockscope>\
                <D:locktype><D:write/></D:locktype><D:owner><D:href>mailto:x@example.test</D:href></D:owner></D:lockinfo>";
    let mut all = vec![("Content-Type", "application/xml; charset=utf-8")];
    all.extend_from_slice(headers);
    client.send("LOCK", path, &all, body.as_bytes())
}

/// The token of the `Lock-Token` header of a LOCK answer, with no angle brackets.
fn token_of(answer: &DavAnswer) -> String {
    let header = answer.header("Lock-Token").unwrap_or_else(|| panic!("no Lock-Token: {}", shown(answer)));
    header.trim().trim_start_matches('<').trim_end_matches('>').to_string()
}

/// An `UNLOCK` of `path` with `token`.
fn unlock(client: &DavClient, path: &str, token: &str) -> DavAnswer {
    client.send("UNLOCK", path, &[("Lock-Token", &format!("<{token}>"))], b"")
}

/// Asserts a 423 with `DAV:lock-token-submitted`.
fn assert_locked(answer: &DavAnswer, what: &str) {
    assert_eq!(answer.status, 423, "{what}: {}", shown(answer));
    assert!(answer.xml().contains("lock-token-submitted"), "{what}: {}", shown(answer));
}

/// U13 (spec 3, 13.4; RFC 4918 sections 7, 9.10, 9.11; fix round 2): Bob's lock of his object binds it at Ann's path
/// too. Ann (a writer of Bob's calendar) gets 423 for a PUT, a DELETE, a MOVE of it, and a COPY and a MOVE onto it, and
/// each row stays. A reader cannot lock (403). A refresh of the lock is 200. Bob's PUT with the token is 204 and keeps
/// the lock (the PUT updates the row in place); Bob's COPY and MOVE with `Overwrite: T` and the token replace the row
/// and drop its lock (UNLOCK then 409); Bob's DELETE with the token is 204.
#[test]
fn a_lock_binds_each_write_of_an_object() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let (bobs, at_ann) = (object(bob, &seeded.bob_cal, "bob-event.ics"), object(ann, &seeded.bob_cal, "bob-event.ics"));
    let answer = lock(&bob_client, &object(bob, &seeded.home, "home-dst-series.ics"), &[]);
    assert_eq!(answer.status, 403, "a reader cannot lock: {}", shown(&answer));
    let answer = lock(&bob_client, &bobs, &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);
    let tagged = format!("<{bobs}> (<{token}>)");
    let refresh = bob_client.send("LOCK", &bobs, &[("If", &format!("(<{token}>)")), ("Timeout", "Second-60")], b"");
    assert_eq!(refresh.status, 200, "{}", shown(&refresh));

    let before = event_named(&dav, bob, &seeded.bob_cal, "bob-event.ics").unwrap_or_else(|| panic!("no row"));
    assert_locked(&put(&ann_client, &at_ann, &fixture("u02-pass.ics"), &[]), "PUT");
    assert_locked(&ann_client.send("DELETE", &at_ann, &[], b""), "DELETE");
    assert_locked(&send_to(&ann_client, "MOVE", &at_ann, &object(ann, &seeded.work, "m.ics"), &[]), "MOVE of it");
    let ann_allday = object(ann, &seeded.work, "work-allday.ics");
    assert_locked(&send_to(&ann_client, "COPY", &ann_allday, &at_ann, &[("Overwrite", "T")]), "COPY onto it");
    assert_locked(&send_to(&ann_client, "MOVE", &ann_allday, &at_ann, &[("Overwrite", "T")]), "MOVE onto it");
    assert_eq!(event_named(&dav, bob, &seeded.bob_cal, "bob-event.ics"), Some(before));
    assert!(event_named(&dav, ann, &seeded.work, "work-allday.ics").is_some());

    let answer = put(&bob_client, &bobs, &fixture("u02-pass.ics"), &[("If", &format!("(<{token}>)"))]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_locked(&ann_client.send("DELETE", &at_ann, &[], b""), "the PUT keeps the lock");

    let from_home = object(bob, &seeded.home, "home-dst-series.ics");
    let answer = send_to(&bob_client, "COPY", &from_home, &bobs, &[("Overwrite", "T"), ("If", &tagged)]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(unlock(&bob_client, &bobs, &token).status, 409, "the COPY dropped the lock of the replaced row");

    let token = token_of(&lock(&bob_client, &bobs, &[]));
    let tagged = format!("<{bobs}> (<{token}>)");
    let source = object(bob, &seeded.bob_cal, "src.ics");
    assert_eq!(put(&bob_client, &source, &fixture("u01-new.ics"), &[]).status, 201);
    let answer = send_to(&bob_client, "MOVE", &source, &bobs, &[("Overwrite", "T"), ("If", &tagged)]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(unlock(&bob_client, &bobs, &token).status, 409, "the MOVE dropped the lock of the replaced row");

    let token = token_of(&lock(&bob_client, &bobs, &[]));
    let answer = bob_client.send("DELETE", &bobs, &[("If", &format!("(<{token}>)"))], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
}

/// U14 (spec 13.2, 13.4; RFC 4918 sections 7.4, 9.6.1; fix round 2): a lock of a calendar of depth infinity binds a new
/// name in it at the path of another user (423), shows in its `lockdiscovery` and ends with an UNLOCK; then the PUT is
/// 201. A lock of an object blocks the DELETE of its calendar by the owner (423); after the UNLOCK the DELETE is 204. A
/// LOCK of a missing object is 409 and makes no row and no lock.
#[test]
fn a_lock_of_a_calendar_and_the_delete_of_a_calendar() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let bobs_calendar = calendar(bob, &seeded.bob_cal);
    let answer = lock(&bob_client, &bobs_calendar, &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:lockdiscovery/></D:prop></D:propfind>"#;
    let found = bob_client.send("PROPFIND", &bobs_calendar, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert!(found.xml().contains(&token), "{}", shown(&found));
    let new_name = object(ann, &seeded.bob_cal, "new.ics");
    assert_locked(&put(&ann_client, &new_name, &fixture("u02-pass.ics"), &[]), "a new name in a locked calendar");
    assert!(event_named(&dav, ann, &seeded.bob_cal, "new.ics").is_none());
    assert_eq!(unlock(&bob_client, &bobs_calendar, &token).status, 204);
    assert_eq!(put(&ann_client, &new_name, &fixture("u02-pass.ics"), &[]).status, 201);

    let answer = lock(&ann_client, &object(ann, &seeded.bob_cal, "bob-event.ics"), &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);
    assert_locked(&bob_client.send("DELETE", &bobs_calendar, &[], b""), "the DELETE of a calendar with a locked object");
    assert!(event_named(&dav, bob, &seeded.bob_cal, "bob-event.ics").is_some());
    assert_eq!(unlock(&ann_client, &object(ann, &seeded.bob_cal, "bob-event.ics"), &token).status, 204);
    let answer = bob_client.send("DELETE", &bobs_calendar, &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));

    let missing = object(ann, &seeded.work, "none.ics");
    let answer = lock(&ann_client, &missing, &[]);
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_lock_no_object"), "{}", shown(&answer));
    assert!(event_named(&dav, ann, &seeded.work, "none.ics").is_none());
    assert_eq!(put(&ann_client, &missing, &fixture("u02-pass.ics"), &[]).status, 201, "no lock binds the name");
}

/// An edit for [`DavApp::start_edited`]: only the owner of a calendar updates and deletes its events; a `writer`
/// member still creates them.
fn owner_writes_events(app: &Path) {
    for rule in ["update", "delete"] {
        replace_in(
            app,
            "packages/calendar/schema.ts",
            &format!(
                "{rule}: (event): RuleExpr =>\n            or(\n                exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id))),\n                exists(members, (member) => and(eq(member.calendar, event.calendar), eq(member.user, user.id), eq(member.role, 'writer')))\n            ),"
            ),
            &format!(
                "{rule}: (event): RuleExpr => exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id))),"
            ),
        );
    }
}

/// Final review B, minor 5 (S1): the LOCK of a calendar object needs a write privilege on the object itself (the update
/// or delete rule of its row, as PUT and DELETE judge it), not on its calendar. Ann, a `writer` member of Bob's calendar
/// who may create events there but not change Bob's, gets 403 `need-privileges` for a LOCK of Bob's event, as for its
/// PUT; the twin, Bob's LOCK of it, is 200. Bob, a reader of Ann's `Home`, gets 403 for a LOCK of that calendar. With
/// `maxLocksPerUser=1`, Bob's DELETE of his calendar with the token of his object lock ends that lock too: his next lock
/// passes.
#[test]
fn a_lock_of_an_object_needs_its_own_write_privilege() {
    let dav = DavApp::start_edited(owner_writes_events, &["pkg.dav.maxLocksPerUser=1"]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let at_ann = object(ann, &seeded.bob_cal, "bob-event.ics");
    let answer = lock(&ann_client, &at_ann, &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("need-privileges"), "{}", shown(&answer));
    let answer = put(&ann_client, &at_ann, &fixture("u02-pass.ics"), &[]);
    assert_eq!(answer.status, 403, "the PUT is refused too: {}", shown(&answer));
    let answer = put(&ann_client, &object(ann, &seeded.bob_cal, "ann-new.ics"), &fixture("u01-new.ics"), &[]);
    assert_eq!(answer.status, 201, "Ann still creates: {}", shown(&answer));

    let answer = lock(&bob_client, &calendar(bob, &seeded.home), &[]);
    assert_eq!(answer.status, 403, "a reader cannot lock a calendar: {}", shown(&answer));

    let bobs = object(bob, &seeded.bob_cal, "bob-event.ics");
    let answer = lock(&bob_client, &bobs, &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    let token = token_of(&answer);
    let answer = bob_client.send("DELETE", &calendar(bob, &seeded.bob_cal), &[("If", &format!("<{bobs}> (<{token}>)"))], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = lock(&bob_client, &format!("/dav/files/{bob}/drive/Bob%20files/"), &[]);
    assert_eq!(answer.status, 200, "the lock of the object ended with its calendar: {}", shown(&answer));
}

/// U15 (spec 13.2; fix round 2): the `Allow` header of a calendar object and of a calendar lists their methods.
#[test]
fn the_allow_header_of_an_object() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let allow = |path: &str| {
        let answer = client.send("OPTIONS", path, &[], b"");
        assert_eq!(answer.status, 200, "{}", shown(&answer));
        let header = answer.header("Allow").unwrap_or_default().to_string();
        header.split(',').map(|method| method.trim().to_string()).collect::<std::collections::BTreeSet<_>>()
    };
    let want = |methods: &[&str]| methods.iter().map(|method| (*method).to_string()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        allow(&object(ann, &seeded.work, "work-allday.ics")),
        want(&["OPTIONS", "GET", "HEAD", "PUT", "DELETE", "COPY", "MOVE", "PROPFIND", "LOCK", "UNLOCK"])
    );
    assert_eq!(allow(&calendar(ann, &seeded.work)), want(&["OPTIONS", "PROPFIND", "PROPPATCH", "DELETE", "REPORT", "LOCK", "UNLOCK"]));
}

/// U16 (RFC 4918 section 9.8.4; fix round 2): a COPY with `Overwrite: F` onto an object is 412 and changes nothing; the
/// twin with `Overwrite: T` is 204. A COPY onto its own path is 403 `dav_same_target`.
#[test]
fn copy_overwrite_and_same_target() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let (source, to) = (object(ann, &seeded.work, "work-allday.ics"), object(ann, &seeded.home, "home-dst-series.ics"));
    let answer = send_to(&client, "COPY", &source, &to, &[("Overwrite", "F")]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let kept = event(&dav, ann, &seeded.dst_series).map(|row| (row["dav_name"].clone(), row["deleted_at"].clone()));
    assert_eq!(kept, Some((json!("home-dst-series.ics"), Value::Null)));
    let answer = send_to(&client, "COPY", &source, &to, &[("Overwrite", "T")]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let replaced = event(&dav, ann, &seeded.dst_series).map(|row| (row["dav_name"].clone(), row["deleted_at"].is_i64()));
    assert_eq!(replaced, Some((Value::Null, true)));

    let answer = send_to(&client, "COPY", &source, &source, &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_same_target"), "{}", shown(&answer));
}

/// U17 (spec 14.5; fix round 2): a MOVE does not index a text again when the web app changed a mapped value after the
/// last DAV write (the mark is not current): the columns stay as they are, also the floating start. The twin of U11
/// (mark current) indexes it again.
#[test]
fn a_move_keeps_the_columns_of_a_changed_row() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let floating = object(ann, &seeded.work, "floating.ics");
    assert_eq!(put(&client, &floating, &fixture("u07-floating.ics"), &[]).status, 201);
    let row = event_named(&dav, ann, &seeded.work, "floating.ics").unwrap_or_else(|| panic!("no row"));
    let id = row["id"].as_str().unwrap_or_default().to_string();
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": id, "set": { "title": "Changed on the web" } }]));
    let answer = send_to(&client, "MOVE", &floating, &object(ann, &seeded.home, "floating.ics"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let moved = event(&dav, ann, &id).unwrap_or_else(|| panic!("no row"));
    assert_eq!((&moved["calendar"], &moved["start"], &moved["title"]), (&json!(seeded.home), &row["start"], &json!("Changed on the web")));
    assert_eq!(moved["ics_mark"], row["ics_mark"], "the mark stays");
}
