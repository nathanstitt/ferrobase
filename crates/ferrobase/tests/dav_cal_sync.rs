//! `sync-collection` (RFC 6578) of calendars, the calendar properties `getctag` and `sync-token`, and the trim of the sync
//! names of calendars (plan dav-3, Task 9c, H4-H6, H8, H9, H11; DAV spec 17.1-17.3; plan ruling 14; S1, S16, S18, S24,
//! S27). Each `.ics` input is a file in `crates/ferrobase-pkg-dav/tests/fixtures/ical/`.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer or a frame of a sync socket. No
//! password and no `Authorization` header goes into a failure message: each assert names a status, a header of the
//! answer or a body of the answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use dav_support::report::{response_blocks, responses_with_status};
use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const OK: &str = "HTTP/1.1 200 OK";
const NOT_FOUND: &str = "HTTP/1.1 404 Not Found";

/// The namespaces of each request body of this file.
const NAMESPACES: &str = r#"xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/""#;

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

/// A `sync-collection` REPORT of `path` with `token` (none: a first sync) for `getetag` and `calendar-data`.
fn report(client: &DavClient, path: &str, token: Option<&str>) -> DavAnswer {
    report_props(client, path, token, "<D:getetag/><C:calendar-data/>")
}

/// A `sync-collection` REPORT of `path` with `token` (none: a first sync) for the inner XML `props` of `D:prop`.
fn report_props(client: &DavClient, path: &str, token: Option<&str>, props: &str) -> DavAnswer {
    let token = token.map_or_else(|| "<D:sync-token/>".to_string(), |token| format!("<D:sync-token>{token}</D:sync-token>"));
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection {NAMESPACES} xmlns:X="urn:example:n1">{token}<D:sync-level>1</D:sync-level><D:prop>{props}</D:prop></D:sync-collection>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes())
}

/// The token of a sync of `path` from `token` with `nresults` 1, for `getetag`.
fn sync_one(client: &DavClient, path: &str, token: &str) -> String {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection {NAMESPACES}><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:limit><D:nresults>1</D:nresults></D:limit><D:prop><D:getetag/></D:prop></D:sync-collection>"#
    );
    let answer = client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    token_of(&answer.xml())
}

/// The multistatus of a `PROPFIND` with `Depth: 1` of `path` for `getetag`.
fn listing(client: &DavClient, path: &str) -> String {
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:getetag/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", path, &[("Depth", "1"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    answer.xml()
}

/// One member of a sync answer: its status, its `getetag` and its `calendar-data`.
type Member = (String, Option<String>, Option<String>);

/// A sync of `path` that must answer 207: its members by href and its new token.
fn sync(client: &DavClient, path: &str, token: Option<&str>) -> (BTreeMap<String, Member>, String) {
    let answer = report(client, path, token);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    (responses_with_status(&answer), token_of(&answer.xml()))
}

/// The statuses of `members`.
fn statuses(members: &BTreeMap<String, Member>) -> BTreeMap<String, String> {
    members.iter().map(|(href, (status, _, _))| (href.clone(), status.clone())).collect()
}

/// The map of the objects `names` of `base` to `status`.
fn expect(user: &str, calendar_id: &str, entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries.iter().map(|(name, status)| (object(user, calendar_id, name), (*status).to_string())).collect()
}

/// The `sync-token` of a multistatus.
fn token_of(xml: &str) -> String {
    let token = xml.split("<D:sync-token>").nth(1).and_then(|rest| rest.split("</D:sync-token>").next());
    token.unwrap_or_else(|| panic!("no sync-token in {xml}")).to_string()
}

/// The text of the property element `local` (with the prefix `prefix`) in `xml`.
fn prop_text(xml: &str, prefix: &str, local: &str) -> Option<String> {
    let open = format!("<{prefix}:{local}>");
    xml.split(&open).nth(1).and_then(|rest| rest.split(&format!("</{prefix}:{local}>")).next()).map(str::to_string)
}

/// The `getctag` and the `sync-token` property of the calendar `path`, read by PROPFIND `Depth: 0`.
fn values(client: &DavClient, path: &str) -> (String, String) {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind {NAMESPACES}><D:prop><CS:getctag/><D:sync-token/></D:prop></D:propfind>"#
    );
    let answer = client.send("PROPFIND", path, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let tag = prop_text(&xml, "CS", "getctag").unwrap_or_else(|| panic!("no getctag: {xml}"));
    let token = prop_text(&xml, "D", "sync-token").unwrap_or_else(|| panic!("no sync-token: {xml}"));
    (tag, token)
}

/// The `getctag` of the calendar `path`.
fn ctag(client: &DavClient, path: &str) -> String {
    values(client, path).0
}

fn put(client: &DavClient, path: &str, body: &[u8]) {
    let answer = client.send("PUT", path, &[("Content-Type", "text/calendar; charset=utf-8")], body);
    assert_eq!(answer.status, 201, "PUT {path}: {}", shown(&answer));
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

/// The answer of the trim of the test seam (`POST /dav/_test/trim`): the counts of the removed rows.
fn trim(dav: &DavApp) -> Value {
    let answer = dav.client(ANN).anonymous().send("POST", "/dav/_test/trim", &[], b"");
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    serde_json::from_slice(&answer.body).unwrap_or_else(|_| panic!("no JSON answer: {}", shown(&answer)))
}

/// The database id of the data directory of `dav`: `_meta('database_id')`, read with no write.
fn database_id(dav: &DavApp) -> u64 {
    let conn = read_only(dav);
    let id: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).unwrap();
    // The core keeps the bits of the u64 in the i64 column.
    u64::from_le_bytes(id.to_le_bytes())
}

/// The horizon of the live watch of the events (`calendar/events`, `calendar`), read with no write.
fn events_horizon(dav: &DavApp) -> u64 {
    let conn = read_only(dav);
    let seq: i64 = conn
        .query_row("SELECT seq FROM _horizons WHERE collection = 'calendar/events' AND scope_column = 'calendar' AND live = 1", [], |row| {
            row.get(0)
        })
        .unwrap();
    u64::try_from(seq).unwrap()
}

fn read_only(dav: &DavApp) -> rusqlite::Connection {
    let file = dav.data.path().join("db/data.sqlite");
    ferrobase_data::connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// The text of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// H4 (spec 17.3; B5): the `getctag` of `Work` is `<database id>-<seq>`; it changes after a PUT, after a web delete and
/// after a PROPPATCH of `displayname` (the calendar row), and not after a change in `Home`. Ann lists `Work` after the PUT
/// (`PROPFIND` with `Depth: 1`): a delete moves the ctag of a user who got the row from a listing (Task 4b fix round 1, I3),
/// to a value that it did not have before.
#[test]
fn the_ctag_moves() {
    let (dav, log) = DavApp::start_names_logged(|_| {});
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let work = calendar(ann, &seeded.work);
    let first = ctag(&client, &work);
    let (database, _) = first.split_once('-').unwrap_or_else(|| panic!("not a ctag: {first}"));
    assert_eq!(database.parse::<u64>().unwrap(), database_id(&dav), "{first}");

    put(&client, &object(ann, &seeded.work, "h4-new.ics"), &fixture("sync", "h4-new.ics"));
    let after_put = ctag(&client, &work);
    assert_ne!(after_put, first, "a PUT");
    assert!(listing(&client, &work).contains(&object(ann, &seeded.work, "h4-new.ics")));
    assert!(log.names_done()["fields"]["written"].as_u64().is_some_and(|written| written > 0), "the listing keeps its names");
    let new_id = event_id(&dav, ann, &seeded.work, "h4-new.ics");
    web_write(&dav, ann, json!([{ "op": "delete", "collection": "calendar/events", "id": new_id }]));
    let after_delete = ctag(&client, &work);
    assert!(after_delete != after_put && after_delete != first, "a web delete: {first} {after_put} {after_delete}");
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": seeded.dst_series, "set": { "title": "Else" } }]));
    assert_eq!(ctag(&client, &work), after_delete, "a change in Home");
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate {NAMESPACES}><D:set><D:prop><D:displayname>Office</D:displayname></D:prop></D:set></D:propertyupdate>"#
    );
    let answer = client.send("PROPPATCH", &work, &[("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(answer.xml().contains(OK), "{}", shown(&answer));
    assert_ne!(ctag(&client, &work), after_delete, "a PROPPATCH of displayname");
}

/// H5 (spec 17.2; ruling 14; S1): a first sync of `Work` lists each event; after a web title change, a web delete, a MOVE
/// to `Home` and a DAV PUT, a sync with the token gives the changed (200), the deleted (404), the moved (404) and the new
/// (200) object; a second sync gives none. Bob's sync of `Home` (a reader) after the move lists the moved event.
#[test]
fn sync_of_a_calendar() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let work = calendar(ann, &seeded.work);
    let (members, token) = sync(&client, &work, None);
    let all = [("work-series.ics", OK), ("work-allday.ics", OK), ("work-todo.ics", OK)];
    assert_eq!(statuses(&members), expect(ann, &seeded.work, &all));
    assert!(members.values().all(|(_, etag, data)| etag.is_some() && data.is_some()), "{members:?}");
    let bob_home = calendar(bob, &seeded.home);
    let (bob_members, bob_token) = sync(&bob_client, &bob_home, None);
    assert_eq!(statuses(&bob_members), expect(bob, &seeded.home, &[("home-dst-series.ics", OK)]));

    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": seeded.allday, "set": { "title": "Day off" } }]));
    web_write(&dav, ann, json!([{ "op": "delete", "collection": "calendar/events", "id": seeded.todo }]));
    let destination = object(ann, &seeded.home, "work-series.ics");
    let answer = client.send("MOVE", &object(ann, &seeded.work, "work-series.ics"), &[("Destination", &destination)], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    put(&client, &object(ann, &seeded.work, "h5-new.ics"), &fixture("sync", "h5-new.ics"));

    let (members, next) = sync(&client, &work, Some(&token));
    let want = [("work-allday.ics", OK), ("work-todo.ics", NOT_FOUND), ("work-series.ics", NOT_FOUND), ("h5-new.ics", OK)];
    assert_eq!(statuses(&members), expect(ann, &seeded.work, &want));
    let allday = members.get(&object(ann, &seeded.work, "work-allday.ics")).cloned().unwrap_or_default();
    assert!(allday.2.is_some_and(|data| data.contains("Day off")), "{members:?}");
    let (members, _) = sync(&client, &work, Some(&next));
    assert!(members.is_empty(), "{members:?}");

    let (bob_members, _) = sync(&bob_client, &bob_home, Some(&bob_token));
    assert_eq!(statuses(&bob_members), expect(bob, &seeded.home, &[("work-series.ics", OK)]));
}

/// H5b (S1): the rows are read with the user's authority. After Ann's first sync of `Work` (with the read rule that hides
/// each event titled `Hidden`), a web change of the all-day event's title to `Hidden` makes it gone (404 at the name that
/// she got), a new hidden event is not listed, and the twin, a new event with another title, is 200.
#[test]
fn a_row_that_the_rule_hides_is_gone() {
    let dav = DavApp::start_edited(dav_support::hide_titled, &[]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let work = calendar(ann, &seeded.work);
    let (_, token) = sync(&client, &work, None);
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": seeded.allday, "set": { "title": "Hidden" } }]));
    put(&client, &object(ann, &seeded.work, "hidden.ics"), &fixture("query", "q06-hidden.ics"));
    put(&client, &object(ann, &seeded.work, "shown.ics"), &fixture("query", "q06-shown.ics"));
    let answer = report(&client, &work, Some(&token));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let want = [("work-allday.ics", NOT_FOUND), ("shown.ics", OK)];
    assert_eq!(statuses(&responses_with_status(&answer)), expect(ann, &seeded.work, &want));
    assert!(!answer.xml().contains("Hidden") && !answer.xml().contains("q06-hidden"), "{}", shown(&answer));
}

/// One step of the as-user values (Task 4b): the `getctag` and the `sync-token` property of `path` for `client` before and
/// after `change`. Both move when `moves`, else both stay. Then a sync from the property token before the change gives
/// the statuses of its members, and its token is the property token after it (a client that compares them is done).
fn as_user_step(client: &DavClient, path: &str, what: &str, moves: bool, change: impl FnOnce()) -> BTreeMap<String, String> {
    let before = values(client, path);
    change();
    let after = values(client, path);
    if moves {
        assert!(after.0 != before.0 && after.1 != before.1, "{what}: the ctag and the token move: {before:?} {after:?}");
    } else {
        assert_eq!(after, before, "{what}: the ctag and the token stay");
        // A page counts only the changes that the user sees (Task 4b fix round 1, I1): no cut page names a hidden change.
        assert_eq!(sync_one(client, path, &before.1), after.1, "{what}: the token of a sync with nresults 1");
    }
    let (members, token) = sync(client, path, Some(&before.1));
    assert_eq!(token, values(client, path).1, "{what}: the token of the sync is the sync-token property");
    statuses(&members)
}

/// H12 (Task 4b; spec 17.3; S1): Bob's `getctag` and `sync-token` of Ann's `Home` are computed as Bob. They stay after an
/// add, a change, a move out and a delete of an event that he cannot read (Ann, the owner, reads it), and a sync from the
/// token gives no member (the red of a sync that reads with full authority is the change step). They move after a change
/// of an event that he reads, after an event that he saw becomes hidden and readable again, and after a delete and a move
/// out of an event that he saw; a sync from the token of the property before each change gives that change.
#[test]
fn the_ctag_and_the_token_of_a_calendar_are_the_users() {
    let dav = DavApp::start_edited(dav_support::hide_titled_from_members, &[]);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, client) = (dav.client(ANN), dav.client(BOB));
    let path = calendar(bob, &seeded.home);
    let want = |entries: &[(&str, &str)]| expect(bob, &seeded.home, entries);
    let (members, _) = sync(&client, &path, None);
    assert_eq!(statuses(&members), want(&[("home-dst-series.ics", OK)]));
    let seen = || put(&ann_client, &object(ann, &seeded.home, "seen.ics"), &fixture("sync", "h5-new.ics"));
    assert_eq!(as_user_step(&client, &path, "a new event", true, seen), want(&[("seen.ics", OK)]));

    let hidden = || {
        put(&ann_client, &object(ann, &seeded.home, "hidden-a.ics"), &fixture("put", "u04-hidden.ics"));
        put(&ann_client, &object(ann, &seeded.home, "hidden-b.ics"), &fixture("query", "q06-hidden.ics"));
    };
    assert_eq!(as_user_step(&client, &path, "an add of hidden events", false, hidden), BTreeMap::new());
    let set = |id: &str, set: Value| json!([{ "op": "update", "collection": "calendar/events", "id": id, "set": set }]);
    let change = || web_write(&dav, ann, set(&event_id(&dav, ann, &seeded.home, "hidden-a.ics"), json!({ "description": "changed" })));
    assert_eq!(as_user_step(&client, &path, "a change of a hidden event", false, change), BTreeMap::new());
    let move_out = || {
        let destination = object(ann, &seeded.work, "hidden-a.ics");
        let answer = ann_client.send("MOVE", &object(ann, &seeded.home, "hidden-a.ics"), &[("Destination", &destination)], b"");
        assert_eq!(answer.status, 201, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&client, &path, "a move out of a hidden event", false, move_out), BTreeMap::new());
    let delete = || {
        let answer = ann_client.send("DELETE", &object(ann, &seeded.home, "hidden-b.ics"), &[], b"");
        assert_eq!(answer.status, 204, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&client, &path, "a delete of a hidden event", false, delete), BTreeMap::new());

    // The event that changes, becomes hidden or leaves is never the newest change that Bob sees before the step (the
    // newest one would move the values also with no name for it).
    let series = &seeded.dst_series;
    let change = || web_write(&dav, ann, set(series, json!({ "description": "changed" })));
    assert_eq!(as_user_step(&client, &path, "a change", true, change), want(&[("home-dst-series.ics", OK)]));
    let seen_id = event_id(&dav, ann, &seeded.home, "seen.ics");
    let hide = || web_write(&dav, ann, set(&seen_id, json!({ "title": "Hidden" })));
    assert_eq!(as_user_step(&client, &path, "a seen event becomes hidden", true, hide), want(&[("seen.ics", NOT_FOUND)]));
    let show = || web_write(&dav, ann, set(&seen_id, json!({ "title": "Shown" })));
    assert_eq!(as_user_step(&client, &path, "the event becomes readable", true, show), want(&[("seen.ics", OK)]));
    let delete = || {
        let answer = ann_client.send("DELETE", &object(ann, &seeded.home, "home-dst-series.ics"), &[], b"");
        assert_eq!(answer.status, 204, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&client, &path, "a delete of a seen event", true, delete), want(&[("home-dst-series.ics", NOT_FOUND)]));
    let newest = || put(&ann_client, &object(ann, &seeded.home, "newest.ics"), &fixture("sync", "h4-new.ics"));
    assert_eq!(as_user_step(&client, &path, "a newer event", true, newest), want(&[("newest.ics", OK)]));
    let move_out = || {
        let destination = object(ann, &seeded.work, "seen.ics");
        let answer = ann_client.send("MOVE", &object(ann, &seeded.home, "seen.ics"), &[("Destination", &destination)], b"");
        assert_eq!(answer.status, 201, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&client, &path, "a move out of a seen event", true, move_out), want(&[("seen.ics", NOT_FOUND)]));
}

/// H13 (Task 4b fix round 1, I3; spec 17.2, 17.3): a listing keeps the names that it gives Bob, once. The first `PROPFIND`
/// with `Depth: 1` of Ann's `Home` writes the three names that Bob reads; a second one, a `calendar-query` and a
/// `calendar-multiget` of the same events write nothing. Then the delete of a listed event that Bob never got from a sync
/// moves his ctag, and a sync from the token before it gives the event as gone (404); the delete of a hidden event does
/// not move it.
#[test]
fn a_listing_keeps_its_names_once() {
    let (dav, log) = DavApp::start_names_logged(dav_support::hide_titled_from_members);
    let seeded = &dav.seeded;
    let (ann, bob) = (&seeded.ann, &seeded.bob);
    let (ann_client, client) = (dav.client(ANN), dav.client(BOB));
    let path = calendar(bob, &seeded.home);
    put(&ann_client, &object(ann, &seeded.home, "listed.ics"), &fixture("sync", "h5-new.ics"));
    put(&ann_client, &object(ann, &seeded.home, "newest.ics"), &fixture("sync", "h4-new.ics"));
    put(&ann_client, &object(ann, &seeded.home, "hidden.ics"), &fixture("put", "u04-hidden.ics"));
    let listed = object(bob, &seeded.home, "listed.ics");
    // The listing does not wait for its name task; the test waits for the end of each task.
    let written = || log.names_done()["fields"]["written"].clone();
    let first = listing(&client, &path);
    assert!(first.contains(&listed) && !first.contains("hidden.ics"), "{first}");
    assert_eq!(written(), json!(3), "the first listing writes the three names that Bob reads");
    assert_eq!(listing(&client, &path), first, "a second listing");
    assert_eq!(written(), json!(0), "a second listing");
    let query = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query {NAMESPACES}><D:prop><D:getetag/></D:prop><C:filter><C:comp-filter name="VCALENDAR"/></C:filter></C:calendar-query>"#
    );
    let answer = client.send("REPORT", &path, &[("Content-Type", "application/xml"), ("Depth", "1")], query.as_bytes());
    assert!(answer.status == 207 && answer.xml().contains(&listed), "{}", shown(&answer));
    assert_eq!(written(), json!(0), "a calendar-query");
    let multiget = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-multiget {NAMESPACES}><D:prop><D:getetag/></D:prop><D:href>{listed}</D:href></C:calendar-multiget>"#
    );
    let answer = client.send("REPORT", &path, &[("Content-Type", "application/xml"), ("Depth", "1")], multiget.as_bytes());
    assert!(answer.status == 207 && answer.xml().contains("<D:getetag>"), "{}", shown(&answer));
    assert_eq!(written(), json!(0), "a multiget");

    let delete = |name: &str| {
        let answer = ann_client.send("DELETE", &object(ann, &seeded.home, name), &[], b"");
        assert_eq!(answer.status, 204, "{}", shown(&answer));
    };
    let before = values(&client, &path);
    delete("hidden.ics");
    assert_eq!(values(&client, &path), before, "a delete of a hidden event");
    delete("listed.ics");
    let after = values(&client, &path);
    assert!(after.0 != before.0 && after.1 != before.1, "a delete of a listed event: {before:?} {after:?}");
    let (members, token) = sync(&client, &path, Some(&before.1));
    assert_eq!(statuses(&members), expect(bob, &seeded.home, &[("listed.ics", NOT_FOUND)]));
    assert_eq!(token, after.1);
}

/// H5, the twin of K10 (D6): a file sync token of `drive` made while the calendar entry is not valid (so not watched)
/// stays valid after a start whose mapping step watches the calendar entry too: the folder watch was not replaced.
#[test]
fn a_file_token_stays_valid_after_the_calendar_watch() {
    const OBJECTS_PARENT: &str = "        parent: 'calendar',\n        raw: 'ics',";
    const BROKEN: &str = "        parent: 'no_such_column',\n        raw: 'ics',";
    let dav = DavApp::start_edited(|app| replace_in(app, "packages/calendar/server/index.ts", OBJECTS_PARENT, BROKEN), &[]);
    let (ann, client) = (dav.seeded.ann.clone(), dav.client(ANN));
    let work = calendar(&ann, &dav.seeded.work);
    let shared = format!("/dav/files/{ann}/drive/Documents/Shared/");
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection xmlns:D="DAV:"><D:sync-token/><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#;
    let answer = client.send("REPORT", &shared, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let token = token_of(&answer.xml());
    let answer = client.send("PROPFIND", &work, &[("Depth", "0")], b"");
    assert_eq!(answer.status, 404, "the calendar entry is not valid: {}", shown(&answer));

    replace_in(dav.app.path(), "packages/calendar/server/index.ts", BROKEN, OBJECTS_PARENT);
    let dav = dav.restart(&[]);
    let client = dav.client(ANN);
    let (members, _) = sync(&client, &work, None);
    assert_eq!(members.len(), 3, "the calendar entry is valid now: {members:?}");
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection xmlns:D="DAV:"><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#
    );
    let answer = client.send("REPORT", &shared, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "the file token from before the calendar watch: {}", shown(&answer));
}

/// H11 (F9; D8): after Ann's sync of `Home` and a DAV DELETE in it, the trim keeps the sync names of `Home` (the departure
/// is above the horizon: a valid token needs its 404); after the web delete of the calendar row, the trim removes them.
#[test]
fn the_trim_of_sync_names_of_calendars() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let home = calendar(ann, &seeded.home);
    let (members, token) = sync(&client, &home, None);
    assert_eq!(statuses(&members), expect(ann, &seeded.home, &[("home-dst-series.ics", OK)]));
    let answer = client.send("DELETE", &object(ann, &seeded.home, "home-dst-series.ics"), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(trim(&dav)["names"], 0, "the names of a live calendar stay");
    let (members, _) = sync(&client, &home, Some(&token));
    assert_eq!(statuses(&members), expect(ann, &seeded.home, &[("home-dst-series.ics", NOT_FOUND)]), "the name gave the 404");

    web_write(&dav, ann, json!([{ "op": "delete", "collection": "calendar/calendars", "id": seeded.home }]));
    assert_eq!(trim(&dav)["names"], 1, "the names of a gone calendar go");
}

/// H6 (spec 16.3; T9-A): after a web edit of the series, its `getetag` and `calendar-data` in the sync answer are those of
/// its GET (the merged text), and the ETag is not the one of the first sync.
#[test]
fn a_web_edit_changes_the_etag_in_sync() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let work = calendar(ann, &seeded.work);
    let href = object(ann, &seeded.work, "work-series.ics");
    let (members, token) = sync(&client, &work, None);
    let before = members.get(&href).and_then(|member| member.1.clone()).unwrap_or_else(|| panic!("{members:?}"));
    web_write(&dav, ann, json!([{ "op": "update", "collection": "calendar/events", "id": seeded.series, "set": { "title": "Renamed" } }]));
    let (members, _) = sync(&client, &work, Some(&token));
    let get = client.send("GET", &href, &[], b"");
    assert_eq!(get.status, 200, "{}", shown(&get));
    let text = String::from_utf8(get.body.clone()).unwrap_or_default();
    assert!(text.contains("SUMMARY:Renamed"), "{text}");
    let want = (OK.to_string(), get.header("etag").map(str::to_string), Some(text));
    assert_eq!(members.get(&href), Some(&want), "{members:?}");
    assert_ne!(want.1, Some(before), "a new ETag");
}

/// H8 (S18; spec 17.2): with `maxTreeItems=2`, a first sync of `Work` (3 events) is 507 `number-of-matches-within-limits`
/// with no token; a first sync of `Home` (1 event) passes. A token at the horizon is valid; a token below it is 403
/// `valid-sync-token`.
#[test]
fn a_first_sync_above_max_tree_items_is_507() {
    let dav = DavApp::start_with(&["pkg.dav.maxTreeItems=2"]);
    let seeded = &dav.seeded;
    let (ann, client) = (&seeded.ann, dav.client(ANN));
    let answer = report(&client, &calendar(ann, &seeded.work), None);
    assert_eq!(answer.status, 507, "{}", shown(&answer));
    assert!(answer.xml().contains("<D:number-of-matches-within-limits/>"), "{}", shown(&answer));
    assert!(!answer.xml().contains("sync-token"), "{}", shown(&answer));
    let home = calendar(ann, &seeded.home);
    let (members, _) = sync(&client, &home, None);
    assert_eq!(statuses(&members), expect(ann, &seeded.home, &[("home-dst-series.ics", OK)]));

    let horizon = events_horizon(&dav);
    assert!(horizon > 0, "the watch has a horizon");
    let token_at = |seq: u64| format!("urn:ferrobase:dav:sync:{}:calendar:{}:{seq}", database_id(&dav), seeded.home);
    let (members, _) = sync(&client, &home, Some(&token_at(horizon)));
    assert!(members.is_empty(), "no change after the horizon: {members:?}");
    let answer = report(&client, &home, Some(&token_at(horizon - 1)));
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("<D:valid-sync-token/>"), "{}", shown(&answer));
}

/// H9 (S27): after a restart of the app, the sync token of `Work` is still valid (no member), and its `sync-token`
/// property, its `getctag`, the path of a client segment and the ETags of its events are the same.
#[test]
fn tokens_and_ctags_survive_a_restart() {
    const SEGMENT: &str = "9F3B1C2A-0000-4000-8000-0000000000C9";
    let dav = DavApp::start();
    let (ann, work_id) = (dav.seeded.ann.clone(), dav.seeded.work.clone());
    let client = dav.client(ANN);
    let segment = calendar(&ann, SEGMENT);
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:mkcalendar {NAMESPACES}><D:set><D:prop><D:displayname>Kept</D:displayname></D:prop></D:set></C:mkcalendar>"#
    );
    let answer = client.send("MKCALENDAR", &segment, &[("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let work = calendar(&ann, &work_id);
    let (members, token) = sync(&client, &work, None);
    let before = values(&client, &work);
    let segment_values = values(&client, &segment);

    let dav = dav.restart(&[]);
    let client = dav.client(ANN);
    let (changes, _) = sync(&client, &work, Some(&token));
    assert!(changes.is_empty(), "the token is valid and nothing changed: {changes:?}");
    assert_eq!(values(&client, &work), before, "the ctag and the sync-token of Work");
    assert_eq!(values(&client, &segment), segment_values, "the calendar of the segment");
    let (again, _) = sync(&client, &work, None);
    let etags = |members: &BTreeMap<String, Member>| -> BTreeSet<(String, Option<String>)> {
        members.iter().map(|(href, (_, etag, _))| (href.clone(), etag.clone())).collect()
    };
    assert_eq!(etags(&again), etags(&members), "the ETags");
    assert_eq!(etags(&members).len(), 3, "{members:?}");
}

/// The answer bound of the tests of the cut (`maxAnswerBytes`): about two commits of three web-made events.
const SMALL_ANSWER: &str = "pkg.dav.maxAnswerBytes=6144";

/// A new empty calendar of Ann, made by the web app: its id.
fn new_calendar(dav: &DavApp, key: &str) -> String {
    let row = json!({ "id": test_id(key), "owner": dav.seeded.ann, "name": key });
    web_write(dav, &dav.seeded.ann, json!([{ "op": "insert", "collection": "calendar/calendars", "row": row }]));
    test_id(key)
}

/// One web write (one commit) of `count` events of `calendar_id`, with the ids `<prefix>-<n>`: their DAV names.
fn insert_events(dav: &DavApp, calendar_id: &str, prefix: &str, count: usize) -> Vec<String> {
    let keys: Vec<String> = (0..count).map(|index| format!("{prefix}-{index}")).collect();
    insert_keyed(dav, calendar_id, &keys)
}

/// One web write (one commit) of one event of `calendar_id` for each key of `keys` (its id is `test_id(key)`): their
/// DAV names.
fn insert_keyed(dav: &DavApp, calendar_id: &str, keys: &[String]) -> Vec<String> {
    let mut ops = Vec::new();
    let mut names = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        let start = 1_784_116_800_000_i64 + i64::try_from(index).unwrap() * 3_600_000;
        let row = json!({
            "id": test_id(key), "calendar": calendar_id, "ical_uid": format!("{key}@example.test"), "kind": "VEVENT",
            "title": format!("Event {key}"), "start": start, "ends": start + 1_800_000, "all_day": false,
        });
        ops.push(json!({ "op": "insert", "collection": "calendar/events", "row": row }));
        names.push(format!("{}.ics", test_id(key)));
    }
    web_write(dav, &dav.seeded.ann, Value::Array(ops));
    names
}

/// True when the answer has the 507 `response` of RFC 6578 3.6 for the request URI `path`.
fn is_cut(answer: &DavAnswer, path: &str) -> bool {
    response_blocks(answer).iter().any(|block| block.contains(&format!("<D:href>{path}</D:href>")) && block.contains("HTTP/1.1 507 "))
}

/// The hrefs of the responses of `answer` whose `calendar-data` is a 404 propstat (the short form of ruling T9c-A).
fn short_forms(answer: &DavAnswer) -> BTreeSet<String> {
    response_blocks(answer)
        .into_iter()
        .filter(|block| block.contains("<C:calendar-data/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status>"))
        .filter_map(|block| block.split("<D:href>").nth(1)?.split("</D:href>").next().map(str::to_string))
        .collect()
}

/// I1 (S16; RFC 6578 3.6): with `maxAnswerBytes` of a few KiB, four commits of three events come in answers that each
/// end at a whole commit, with the 507 for the request URI and a token; the next sync continues from it. Each event
/// comes one time, with its `calendar-data`, and no answer passes the bound. The ids fall against the commit order (the
/// first commit has the largest ids), so a read in id order cannot end on a whole commit.
#[test]
fn a_cut_answer_ends_on_a_commit_and_continues() {
    let dav = DavApp::start_with(&[SMALL_ANSWER]);
    let client = dav.client(ANN);
    let ann = dav.seeded.ann.clone();
    let id = new_calendar(&dav, "i1-cal");
    let path = calendar(&ann, &id);
    let (_, mut token) = sync(&client, &path, None);
    let mut keys: Vec<String> = (0..12).map(|index| format!("i1-{index}")).collect();
    keys.sort_by_key(|key| std::cmp::Reverse(test_id(key)));
    let commits: Vec<Vec<String>> = keys.chunks(3).map(|commit| insert_keyed(&dav, &id, commit)).collect();
    let mut seen: Vec<String> = Vec::new();
    let mut cuts = 0;
    for round in 0..8 {
        let answer = report(&client, &path, Some(&token));
        assert_eq!(answer.status, 207, "round {round}: {}", shown(&answer));
        assert!(answer.body.len() <= 6144, "round {round}: {} bytes", answer.body.len());
        assert!(short_forms(&answer).is_empty(), "round {round}: {}", shown(&answer));
        let cut = is_cut(&answer, &path);
        let mut members = statuses(&responses_with_status(&answer));
        members.remove(&path);
        for names in &commits {
            let held = names.iter().filter(|name| members.contains_key(&object(&ann, &id, name))).count();
            assert!(held == 0 || held == names.len(), "round {round}: a commit is whole or absent: {}", shown(&answer));
        }
        seen.extend(members.into_keys());
        token = token_of(&answer.xml());
        if !cut {
            break;
        }
        cuts += 1;
    }
    assert!(cuts >= 1, "the bound cut an answer");
    let want: Vec<String> = commits.iter().flatten().map(|name| object(&ann, &id, name)).collect();
    let mut sorted = seen.clone();
    sorted.sort();
    let mut want_sorted = want.clone();
    want_sorted.sort();
    assert_eq!(sorted, want_sorted, "each event one time");
    let (members, _) = sync(&client, &path, Some(&token));
    assert!(members.is_empty(), "{members:?}");
}

/// T9c-A: one commit larger than `maxAnswerBytes` is never cut: the token sync is 207 with each event (`getetag` 200),
/// the events past the bound have a 404 `calendar-data`, there is no 507 and the token covers the commit. The twin: the
/// first events have their `calendar-data`.
#[test]
fn one_commit_over_the_bound_has_short_forms() {
    let dav = DavApp::start_with(&[SMALL_ANSWER]);
    let client = dav.client(ANN);
    let ann = dav.seeded.ann.clone();
    let id = new_calendar(&dav, "t9ca-cal");
    let path = calendar(&ann, &id);
    let (_, token) = sync(&client, &path, None);
    let names = insert_events(&dav, &id, "t9ca", 20);
    let answer = report(&client, &path, Some(&token));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(!is_cut(&answer, &path), "{}", shown(&answer));
    let members = responses_with_status(&answer);
    let want: BTreeMap<String, String> = names.iter().map(|name| (object(&ann, &id, name), OK.to_string())).collect();
    assert_eq!(statuses(&members), want);
    assert!(members.values().all(|(_, etag, _)| etag.is_some()), "{}", shown(&answer));
    let short = short_forms(&answer);
    assert!(!short.is_empty() && short.len() < names.len(), "{}", shown(&answer));
    assert!(members.iter().all(|(href, (_, _, data))| short.contains(href) != data.is_some()), "{}", shown(&answer));
    let (members, _) = sync(&client, &path, Some(&token_of(&answer.xml())));
    assert!(members.is_empty(), "the token covers the commit: {members:?}");
}

/// T9c-A: a first sync larger than `maxAnswerBytes` is 207 with each event and a token (never 507 for its size); the
/// events past the bound have a 404 `calendar-data`.
#[test]
fn a_first_sync_over_the_bound_has_a_token() {
    let dav = DavApp::start_with(&[SMALL_ANSWER]);
    let client = dav.client(ANN);
    let ann = dav.seeded.ann.clone();
    let id = new_calendar(&dav, "t9cb-cal");
    let path = calendar(&ann, &id);
    let names = insert_events(&dav, &id, "t9cb", 20);
    let answer = report(&client, &path, None);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(!is_cut(&answer, &path), "{}", shown(&answer));
    let members = responses_with_status(&answer);
    assert_eq!(members.len(), names.len(), "{}", shown(&answer));
    assert!(!short_forms(&answer).is_empty(), "{}", shown(&answer));
    let (members, _) = sync(&client, &path, Some(&token_of(&answer.xml())));
    assert!(members.is_empty(), "{members:?}");
}

/// N1 (S16; ruling T9c-A): a member past the bound with no cut point has only its href, `getetag` (200) and a 404
/// `calendar-data`: no other asked property. A sync that asks 60 unknown properties for one commit of 20 events stays
/// within the bound plus a short response for each event. The twin: the events within the bound list the 404 names.
#[test]
fn the_short_form_has_no_other_property() {
    let dav = DavApp::start_with(&[SMALL_ANSWER]);
    let client = dav.client(ANN);
    let ann = dav.seeded.ann.clone();
    let id = new_calendar(&dav, "n1-cal");
    let path = calendar(&ann, &id);
    let (_, token) = sync(&client, &path, None);
    let names = insert_events(&dav, &id, "n1", 20);
    let unknown: String = (0..60).map(|index| format!("<X:unknown-property-number-{index:02}/>")).collect();
    let answer = report_props(&client, &path, Some(&token), &format!("<D:getetag/><C:calendar-data/>{unknown}"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let short = short_forms(&answer);
    assert!(!short.is_empty(), "{}", shown(&answer));
    assert!(answer.body.len() <= 6144 + names.len() * 600, "{} bytes: {}", answer.body.len(), shown(&answer));
    for block in response_blocks(&answer) {
        let in_short = short.iter().any(|href| block.contains(&format!("<D:href>{href}</D:href>")));
        assert_eq!(block.contains("unknown-property-number-00"), !in_short, "{block}");
    }
    assert_eq!(responses_with_status(&answer).len(), names.len(), "{}", shown(&answer));
}

/// An SQL-only migration of the calendar package (static text): 20 events with `_seq` 0 in the calendar named `n3-cal`.
const RAW_EVENTS: &str = "-- ferrobase migration, format 1\n-- up\n\
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20) INSERT INTO calendar_events (id, all_day, calendar, ends, ical_uid, kind, start, title) SELECT printf('01N3RAW%019d', i), 0, c.id, 1784116800000 + i * 3600000 + 1800000, printf('n3-%d@example.test', i), 'VEVENT', 1784116800000 + i * 3600000, printf('Raw event %d', i) FROM n, calendar_calendars AS c WHERE c.name = 'n3-cal';\n\
-- down\nDELETE FROM calendar_events WHERE id LIKE '01N3RAW%';\n";

/// N3 (T9c-A; item A): after a raw change (an SQL-only migration) raises the horizon of the events, a first sync whose
/// rows are below the horizon and larger than `maxAnswerBytes` is 207 with each row and a token (no cut point, so no
/// 507): the rows past the bound have a 404 `calendar-data`. The next sync with the token has no member.
#[test]
fn a_first_sync_below_a_raised_horizon_has_a_token() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    let id = new_calendar(&dav, "n3-cal");
    let path = calendar(&ann, &id);
    sync(&dav.client(ANN), &path, None);
    let before = events_horizon(&dav);
    std::fs::write(dav.app.path().join("packages/calendar/migrations/0002_raw.sql"), RAW_EVENTS).unwrap();
    let dav = dav.restart(&[("FERROBASE_PKG_DAV_MAX_ANSWER_BYTES", "6144")]);
    let client = dav.client(ANN);
    assert!(events_horizon(&dav) > before, "the raw change raised the horizon");
    let answer = report(&client, &path, None);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(!is_cut(&answer, &path), "{}", shown(&answer));
    assert_eq!(responses_with_status(&answer).len(), 20, "{}", shown(&answer));
    assert!(!short_forms(&answer).is_empty(), "{}", shown(&answer));
    let (members, _) = sync(&client, &path, Some(&token_of(&answer.xml())));
    assert!(members.is_empty(), "{members:?}");
}

/// Final review A, I1 (S33): a failed `read` hook is a fault, not a refusal. After a first sync of a calendar with one
/// web-made event, a web change makes the hook of that event throw: the sync with the token is 500 with an error id and
/// no new token, so the client keeps its copy and its token (never a 404 for a readable row). The twin: when the hook
/// passes again, the same token gives the event as changed (200).
#[test]
fn a_failed_read_hook_fails_the_sync() {
    let dav = DavApp::start_edited(dav_support::read_hook_throws, &[]);
    let ann = dav.seeded.ann.clone();
    let client = dav.client(ANN);
    let id = new_calendar(&dav, "i1-cal");
    let path = calendar(&ann, &id);
    let names = insert_events(&dav, &id, "i1-ev", 1);
    let (members, token) = sync(&client, &path, None);
    assert_eq!(statuses(&members), expect(&ann, &id, &[(names[0].as_str(), OK)]));
    let event = test_id("i1-ev-0");
    let retitle = |title: &str| {
        web_write(&dav, &ann, json!([{ "op": "update", "collection": "calendar/events", "id": event, "set": { "title": title } }]));
    };

    retitle("Throws");
    let failed = report(&client, &path, Some(&token));
    assert_eq!(failed.status, 500, "{}", shown(&failed));
    let xml = failed.xml();
    assert!(xml.contains("dav_hook_failed") && !xml.contains("sync-token") && !xml.contains(NOT_FOUND), "{xml}");

    retitle("Lunch");
    let (members, _) = sync(&client, &path, Some(&token));
    assert_eq!(statuses(&members), expect(&ann, &id, &[(names[0].as_str(), OK)]));
}
