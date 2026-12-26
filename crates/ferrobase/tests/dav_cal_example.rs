//! The example package `calendar` (plan dav-3, Task 2; DAV spec section 22): the install of `calendar` beside `dav`,
//! and the seed of the calendars, the memberships and the events.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a line, on a frame or on the end of a process.
#![cfg(unix)]
use crate::common;
use crate::dav_support;

use std::collections::BTreeSet;

use common::{ferrobase, guarded_output};
use dav_support::DavApp;
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

/// The ids of `rows` (sync rows).
fn ids(rows: &[Value]) -> BTreeSet<String> {
    rows.iter().map(|row| row["id"].as_str().unwrap_or_default().to_string()).collect()
}

/// The set of `items`, as owned strings.
fn set(items: &[&String]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).clone()).collect()
}

/// E4: the set of `package list` holds `calendar` (a JS package of the app) and `dav` (a Rust package, active).
#[test]
fn the_example_installs_calendar() {
    let dav = DavApp::start();
    let output = guarded_output(&mut ferrobase(&["package", "list", "--data", dav.data.path().to_str().unwrap(), "--json"]));
    assert!(output.status.success(), "package list failed: {}", String::from_utf8_lossy(&output.stderr));
    let list: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = list["packages"].as_array().unwrap();
    assert!(!packages.is_empty(), "{list}");
    let names: BTreeSet<&str> = packages.iter().filter_map(|row| row["name"].as_str()).collect();
    assert!(names.is_superset(&BTreeSet::from(["calendar", "dav"])), "{list}");
    let find = |name: &str| packages.iter().find(|row| row["name"] == name).unwrap_or_else(|| panic!("no package {name} in {list}"));
    assert_eq!(find("calendar")["kind"], "js", "{list}");
    assert_eq!(find("dav")["kind"], "rust", "{list}");
    assert_eq!(find("dav")["state"], "active", "{list}");
}

/// The values of the index columns of one seeded event, as the seed states them (`example/packages/calendar/seed.ts`).
fn index_of(row: &Value) -> Value {
    let keys = [
        "ical_uid",
        "kind",
        "title",
        "description",
        "location",
        "organizer_email",
        "start",
        "ends",
        "all_day",
        "timezone",
        "recurrence",
        "recurrence_end",
        "status",
        "due",
        "busy_status",
        "dav_name",
        "ics_mark",
    ];
    keys.iter().map(|key| (key.to_string(), row[*key].clone())).collect::<serde_json::Map<_, _>>().into()
}

/// The column of each index key of the entry `calendar` (`example/packages/calendar/server/index.ts`).
const INDEX_COLUMNS: [(&str, &str); 15] = [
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

/// Task 4: the stored index columns of `row` are the values of `index_of` of its `.ics` text, with the zone of its
/// calendar (`calendar_tz`) for a floating time.
fn assert_index_is_index_of(row: &Value, calendar_tz: chrono_tz::Tz) {
    use ferrobase_pkg_dav::caldav::index::{IndexCtx, index_of};
    use ferrobase_pkg_dav::caldav::zones::resolve_zones;
    let text = row["ics"].as_str().unwrap_or_else(|| panic!("no ics: {row}"));
    let calcard::Entry::ICalendar(ical) = calcard::Parser::new(text).entry() else { panic!("not an iCalendar text: {text:?}") };
    let (zones, _) = resolve_zones(&ical);
    let index = index_of(&ical, &zones, &IndexCtx { calendar_tz: Some(calendar_tz), max_series_instances: 100_000 })
        .unwrap_or_else(|e| panic!("index_of {}: {e:?}", row["id"]));
    assert_eq!(index.values.0.len(), INDEX_COLUMNS.len(), "{:?}", index.values);
    for (key, column) in INDEX_COLUMNS {
        assert_eq!(index.values.0.get(key), Some(&row[column]), "{key} ({column}) of {}", row["id"]);
    }
}

/// Milliseconds since the epoch of the UTC time `day` (`YYYY-MM-DD`) at `hour`:00.
fn ms(day: &str, hour: u8) -> i64 {
    let parts: Vec<u16> = day.split('-').map(|part| part.parse().unwrap()).collect();
    let month = time::Month::try_from(u8::try_from(parts[1]).unwrap()).unwrap();
    let date = time::Date::from_calendar_date(i32::from(parts[0]), month, u8::try_from(parts[2]).unwrap()).unwrap();
    date.with_hms(hour, 0, 0).unwrap().assume_utc().unix_timestamp() * 1000
}

/// E5: Bob reads `Home` and its events (a `reader` membership), not `Work` and not its events; Ann reads `Bob` (a
/// `writer` membership) and her own calendars. The rows have the index values that the seed states; the series row has
/// its EXDATE and its two overrides in its `.ics`, with CRLF line ends.
#[test]
fn the_seed_makes_calendars_events_and_shares() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;

    let bob_calendars = dav.sync_rows(&seeded.bob, "calendar/calendars");
    assert_eq!(ids(&bob_calendars), set(&[&seeded.home, &seeded.bob_cal]), "{bob_calendars:?}");
    let bob_events = dav.sync_rows(&seeded.bob, "calendar/events");
    let home_events: BTreeSet<String> = bob_events
        .iter()
        .filter(|row| row["calendar"] == seeded.home.as_str())
        .filter_map(|row| row["id"].as_str().map(String::from))
        .collect();
    assert_eq!(home_events, set(&[&seeded.dst_series]), "{bob_events:?}");
    for hidden in [&seeded.series, &seeded.allday, &seeded.todo] {
        assert!(!ids(&bob_events).contains(hidden), "Bob reads the event {hidden} of Work: {bob_events:?}");
    }

    let ann_calendars = dav.sync_rows(&seeded.ann, "calendar/calendars");
    assert_eq!(ids(&ann_calendars), set(&[&seeded.work, &seeded.home, &seeded.bob_cal]), "{ann_calendars:?}");
    let bob_cal = ann_calendars.iter().find(|row| row["id"] == seeded.bob_cal.as_str()).unwrap();
    assert_eq!((&bob_cal["name"], &bob_cal["owner"]), (&json!("Bob"), &json!(seeded.bob)), "{bob_cal}");
    let work = ann_calendars.iter().find(|row| row["id"] == seeded.work.as_str()).unwrap();
    assert_eq!((&work["name"], &work["timezone"]), (&json!("Work"), &json!("Europe/Berlin")), "{work}");

    let ann_events = dav.sync_rows(&seeded.ann, "calendar/events");
    let event =
        |id: &str| ann_events.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("Ann does not read {id}: {ann_events:?}"));
    let series = event(&seeded.series);
    assert_eq!(
        index_of(series),
        json!({
            "ical_uid": "work-series@example.test", "kind": "VEVENT", "title": "Team meeting",
            "description": null, "location": "Room 4", "organizer_email": null,
            "start": ms("2026-01-06", 8), "ends": ms("2026-01-06", 9), "all_day": false,
            "timezone": "Europe/Berlin", "recurrence": "FREQ=WEEKLY;UNTIL=20261229T080000Z;BYDAY=TU",
            "recurrence_end": ms("2026-12-29", 9), "status": null, "due": null, "busy_status": null,
            "dav_name": "work-series.ics", "ics_mark": "",
        })
    );
    let ics = series["ics"].as_str().unwrap();
    assert!(ics.contains("\r\nEXDATE;TZID=Europe/Berlin:20260203T090000\r\n"), "{ics:?}");
    assert!(
        ics.contains("\r\nRECURRENCE-ID;TZID=Europe/Berlin:20260331T090000\r\nDTSTART;TZID=Europe/Berlin:20260331T110000\r\n"),
        "{ics:?}"
    );
    assert!(ics.contains("\r\nRECURRENCE-ID;TZID=Europe/Berlin:20260407T090000\r\n"), "{ics:?}");
    assert!(ics.contains("\r\nSTATUS:CANCELLED\r\n"), "{ics:?}");
    assert!(!ics.replace("\r\n", "").contains('\n'), "each line ends with CRLF: {ics:?}");
    assert!(series["updated"].is_i64(), "the before hook sets updated: {series}");

    assert_eq!(
        index_of(event(&seeded.allday)),
        json!({
            "ical_uid": "work-allday@example.test", "kind": "VEVENT", "title": "Labour Day",
            "description": null, "location": null, "organizer_email": null,
            "start": ms("2026-05-01", 0), "ends": ms("2026-05-02", 0), "all_day": true,
            "timezone": null, "recurrence": null, "recurrence_end": null, "status": null, "due": null,
            "busy_status": "TRANSPARENT", "dav_name": "work-allday.ics", "ics_mark": "",
        })
    );
    assert_eq!(
        index_of(event(&seeded.todo)),
        json!({
            "ical_uid": "work-todo@example.test", "kind": "VTODO", "title": "Send the report",
            "description": null, "location": null, "organizer_email": null,
            "start": ms("2026-05-15", 12), "ends": ms("2026-05-15", 12), "all_day": false,
            "timezone": null, "recurrence": null, "recurrence_end": null, "status": "NEEDS-ACTION",
            "due": ms("2026-05-15", 12), "busy_status": null, "dav_name": "work-todo.ics", "ics_mark": "",
        })
    );
    assert_eq!(
        index_of(event(&seeded.dst_series)),
        json!({
            "ical_uid": "home-dst-series@example.test", "kind": "VEVENT", "title": "Call with New York",
            "description": null, "location": null, "organizer_email": null,
            "start": ms("2026-03-02", 15), "ends": ms("2026-03-02", 16), "all_day": false,
            "timezone": "America/New_York", "recurrence": "FREQ=WEEKLY;COUNT=4;BYDAY=MO",
            "recurrence_end": ms("2026-03-23", 15), "status": null, "due": null, "busy_status": null,
            "dav_name": "home-dst-series.ics", "ics_mark": "",
        })
    );
    let bob_rows: Vec<&Value> = ann_events.iter().filter(|row| row["calendar"] == seeded.bob_cal.as_str()).collect();
    assert_eq!(bob_rows.len(), 1, "Ann reads the event of Bob's calendar: {ann_events:?}");

    // Task 4: each seeded index is the index that `dav` computes from the text, in the zone of its calendar.
    let zone_of = |calendar: &Value| -> chrono_tz::Tz {
        let row = ann_calendars.iter().find(|row| row["id"] == *calendar).unwrap_or_else(|| panic!("no calendar {calendar}"));
        row["timezone"].as_str().unwrap_or("UTC").parse().unwrap_or_else(|e| panic!("{e}"))
    };
    assert!(ann_events.len() >= 5, "{ann_events:?}");
    for row in &ann_events {
        assert_index_is_index_of(row, zone_of(&row["calendar"]));
    }
}

/// A new event of `calendar` with the test id of `key`.
fn new_event(calendar: &str, key: &str) -> Value {
    json!({
        "id": test_id(key), "calendar": calendar, "ical_uid": format!("{key}@example.test"), "kind": "VEVENT",
        "title": key, "start": ms("2026-06-01", 9), "ends": ms("2026-06-01", 10), "all_day": false,
    })
}

/// The `error` of the write of `ops` by `user_id`: null when the write passed.
fn write_error(dav: &DavApp, user_id: &str, ops: Value) -> Value {
    dav.sync_write(user_id, ops)["error"].clone()
}

/// The rules of `calendar/events`: Bob, a `reader` of `Home`, cannot insert an event there (`rule_denied`); Ann, a
/// `writer` of `Bob`, inserts one there; Ann inserts one into her own `Work`. Bob cannot change the event of `Home`.
#[test]
fn a_reader_cannot_write_events_and_a_writer_can() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let insert = |calendar: &str, key: &str| json!([{ "op": "insert", "collection": "calendar/events", "row": new_event(calendar, key) }]);
    assert_eq!(write_error(&dav, &seeded.bob, insert(&seeded.home, "bob-in-home"))["code"], "rule_denied");
    let update = json!([{ "op": "update", "collection": "calendar/events", "id": seeded.dst_series, "set": { "title": "x" } }]);
    assert_eq!(write_error(&dav, &seeded.bob, update)["code"], "rule_denied");
    assert_eq!(write_error(&dav, &seeded.ann, insert(&seeded.bob_cal, "ann-in-bob")), Value::Null);
    assert_eq!(write_error(&dav, &seeded.ann, insert(&seeded.work, "ann-in-work")), Value::Null);
    let rows = dav.sync_rows(&seeded.bob, "calendar/events");
    let added = rows.iter().find(|row| row["id"] == test_id("ann-in-bob").as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert!(added["updated"].is_i64(), "the before hook sets updated: {added}");
}

/// The guard of `calendar/members`: Bob, a `reader` of `Home`, changes the color of his own membership, but not its
/// role (`calendar_member_owner_only`); Ann, the owner of `Home`, changes the role.
#[test]
fn a_member_changes_its_color_and_only_the_owner_its_role() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let membership = ferrobase_data::seed::seed_row_id("calendar", dav_support::SEED_ENV, "home-bob").unwrap();
    let set = |values: Value| json!([{ "op": "update", "collection": "calendar/members", "id": membership, "set": values }]);
    assert_eq!(write_error(&dav, &seeded.bob, set(json!({ "color": "#ff0000" }))), Value::Null);
    let refused = write_error(&dav, &seeded.bob, set(json!({ "role": "writer" })));
    assert_eq!((&refused["code"], &refused["reason"]), (&json!("rejected"), &json!("calendar_member_owner_only")), "{refused}");
    let refused = write_error(&dav, &seeded.bob, set(json!({ "calendar": seeded.work })));
    assert_eq!(refused["reason"], "calendar_member_owner_only", "{refused}");
    assert_eq!(write_error(&dav, &seeded.ann, set(json!({ "role": "writer" }))), Value::Null);
    let rows = dav.sync_rows(&seeded.bob, "calendar/members");
    let row = rows.iter().find(|row| row["id"] == membership.as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!((&row["color"], &row["role"], &row["calendar"]), (&json!("#ff0000"), &json!("writer"), &json!(seeded.home)), "{row}");
}

/// The `error` of the write is `rejected` with the reason `calendar_member_owner_only`.
fn assert_owner_only(error: &Value) {
    assert_eq!((&error["code"], &error["reason"]), (&json!("rejected"), &json!("calendar_member_owner_only")), "{error}");
}

/// Fix round 1, review C1: the owner of one calendar cannot move a membership of his own calendar to another calendar.
/// Bob owns `Bob`, adds himself as a `writer` of it, and then sets the `calendar` of that row to Ann's `Work`: the
/// update is refused, and Bob reads no event of `Work`. A change of `user` is refused too, also for the owner. The twin:
/// Bob's insert of the row passes.
#[test]
fn a_membership_cannot_move_to_another_calendar() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let own = json!({ "id": test_id("bob-self"), "calendar": seeded.bob_cal, "user": seeded.bob, "role": "writer" });
    let insert = json!([{ "op": "insert", "collection": "calendar/members", "row": own }]);
    assert_eq!(write_error(&dav, &seeded.bob, insert), Value::Null);
    let set = |values: Value| json!([{ "op": "update", "collection": "calendar/members", "id": test_id("bob-self"), "set": values }]);
    assert_owner_only(&write_error(&dav, &seeded.bob, set(json!({ "calendar": seeded.work }))));
    assert_owner_only(&write_error(&dav, &seeded.bob, set(json!({ "user": seeded.carl }))));
    let events = dav.sync_rows(&seeded.bob, "calendar/events");
    assert!(!ids(&events).contains(&seeded.series), "Bob reads the series of Work: {events:?}");
    let home_bob = ferrobase_data::seed::seed_row_id("calendar", dav_support::SEED_ENV, "home-bob").unwrap();
    let moved = json!([{ "op": "update", "collection": "calendar/members", "id": home_bob, "set": { "user": seeded.carl } }]);
    assert_owner_only(&write_error(&dav, &seeded.ann, moved));
}

/// Fix round 1, review I2, with the ruling of dav-4 Task 3d on the guard input: for an insert and an update of one
/// membership in one write, the guard gets the row that the insert left as `old`. So a change of `calendar` or `user`
/// is refused, also for the owner; the owner of `Home` changes the `role` and the `color`.
#[test]
fn an_update_of_a_new_membership_in_the_same_write_is_guarded() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let write = |key: &str, set: Value| {
        let row = json!({ "id": test_id(key), "calendar": seeded.home, "user": seeded.carl, "role": "reader" });
        json!([
            { "op": "insert", "collection": "calendar/members", "row": row },
            { "op": "update", "collection": "calendar/members", "id": test_id(key), "set": set },
        ])
    };
    assert_owner_only(&write_error(&dav, &seeded.ann, write("carl-moved", json!({ "calendar": seeded.work }))));
    assert_owner_only(&write_error(&dav, &seeded.ann, write("carl-user", json!({ "user": seeded.bob }))));
    // One write: a stored membership of Carl in `Home` makes a second insert of it a conflict of the unique fields.
    assert_eq!(write_error(&dav, &seeded.ann, write("carl-role", json!({ "role": "writer", "color": "#00ff00" }))), Value::Null);
}

/// Fix round 1: a member cannot change the membership of another member. Bob, a `reader` of `Home`, updates the row of
/// Carl, a member of `Home` too: `not_found` (he cannot read it), and the row keeps its color. The twin: Carl changes it.
#[test]
fn a_member_cannot_change_the_row_of_another_member() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let carl = json!({ "id": test_id("carl-home"), "calendar": seeded.home, "user": seeded.carl, "role": "reader" });
    assert_eq!(write_error(&dav, &seeded.ann, json!([{ "op": "insert", "collection": "calendar/members", "row": carl }])), Value::Null);
    let set =
        |color: &str| json!([{ "op": "update", "collection": "calendar/members", "id": test_id("carl-home"), "set": { "color": color } }]);
    assert_eq!(write_error(&dav, &seeded.bob, set("#000001"))["code"], "not_found");
    assert_eq!(write_error(&dav, &seeded.carl, set("#000002")), Value::Null);
    let rows = dav.sync_rows(&seeded.carl, "calendar/members");
    let row = rows.iter().find(|row| row["id"] == test_id("carl-home").as_str()).unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(row["color"], "#000002", "{row}");
}
