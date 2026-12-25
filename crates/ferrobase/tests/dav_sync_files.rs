//! `sync-collection` (RFC 6578) of file folders, the sync token and the folder properties `sync-token` and `getctag`
//! (plan dav-2, Task 11, Y1-Y7; DAV spec sections 17.1-17.3; plan ruling 12; controller ruling R-P6).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer or a frame of a sync socket. No
//! password and no `Authorization` header goes into a failure message: each assert names a status or a body of the
//! answer.
#![cfg(unix)]
use crate::dav_support;

use std::collections::BTreeMap;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of Ann's folder `Documents/Shared/` (with the end slash).
fn ann_shared(dav: &DavApp) -> String {
    format!("/dav/files/{}/drive/Documents/Shared/", dav.seeded.ann)
}

/// The path of `Shared/` for Bob: a shared root of his (with the end slash).
fn bob_shared(dav: &DavApp) -> String {
    format!("/dav/files/{}/drive/Shared/", dav.seeded.bob)
}

/// A `sync-collection` REPORT of `path` with `token`, `level` and `limit`, for `getetag`.
fn report(client: &DavClient, path: &str, token: Option<&str>, level: &str, limit: Option<usize>) -> DavAnswer {
    let token = token.map_or_else(|| "<D:sync-token/>".to_string(), |token| format!("<D:sync-token>{token}</D:sync-token>"));
    let limit = limit.map_or_default(|limit| format!("<D:limit><D:nresults>{limit}</D:nresults></D:limit>"));
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection xmlns:D="DAV:">{token}<D:sync-level>{level}</D:sync-level>{limit}<D:prop><D:getetag/><D:displayname/></D:prop></D:sync-collection>"#
    );
    client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes())
}

/// A sync of `path` that must answer 207: its members and its new token.
fn sync(client: &DavClient, path: &str, token: Option<&str>) -> (BTreeMap<String, u16>, String) {
    let answer = report(client, path, token, "1", None);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    (members(&answer.xml()), token_of(&answer.xml()))
}

/// Each `response` of a multistatus as (href, status): the status of a response with propstats is 200.
fn members(xml: &str) -> BTreeMap<String, u16> {
    xml.split("<D:response>")
        .skip(1)
        .map(|part| {
            let href = part.strip_prefix("<D:href>").and_then(|rest| rest.split("</D:href>").next()).unwrap_or_default();
            let status = if part.contains("<D:propstat>") {
                200
            } else {
                part.split("<D:status>HTTP/1.1 ").nth(1).and_then(|rest| rest.get(..3)).and_then(|code| code.parse().ok()).unwrap_or(0)
            };
            (href.to_string(), status)
        })
        .collect()
}

/// The `sync-token` of a multistatus.
fn token_of(xml: &str) -> String {
    let token = xml.split("<D:sync-token>").nth(1).and_then(|rest| rest.split("</D:sync-token>").next());
    token.unwrap_or_else(|| panic!("no sync-token in {xml}")).to_string()
}

/// The map of `entries` (a path below `base`, a status).
fn expect(base: &str, entries: &[(&str, u16)]) -> BTreeMap<String, u16> {
    entries.iter().map(|(name, status)| (format!("{base}{name}"), *status)).collect()
}

/// The database id of the data directory of `dav`: `_meta('database_id')`, read with no write.
fn database_id(dav: &DavApp) -> u64 {
    let file = dav.data.path().join("db/data.sqlite");
    let conn = ferrobase_data::connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let id: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).unwrap();
    // The core keeps the bits of the u64 in the i64 column.
    u64::from_le_bytes(id.to_le_bytes())
}

/// The parts of a token `urn:ferrobase:dav:sync:<database id>:<entry>:<scope id>:<seq>`.
fn token_parts(token: &str) -> (u64, String, String, u64) {
    let rest = token.strip_prefix("urn:ferrobase:dav:sync:").unwrap_or_else(|| panic!("not a token: {token}"));
    let parts: Vec<&str> = rest.split(':').collect();
    assert_eq!(parts.len(), 4, "{token}");
    (parts[0].parse().unwrap(), parts[1].to_string(), parts[2].to_string(), parts[3].parse().unwrap())
}

/// A write of `ops` by `user_id` that must pass.
fn write(dav: &DavApp, user_id: &str, ops: Value) {
    let answer = dav.sync_write(user_id, ops.clone());
    assert!(answer["error"].is_null(), "the write {ops} failed: {answer}");
}

/// An update of `set` on the row `id` of `drive/items` by `user_id`, which must pass.
fn update(dav: &DavApp, user_id: &str, id: &str, set: Value) {
    write(dav, user_id, json!([{ "op": "update", "collection": "drive/items", "id": id, "set": set }]));
}

/// An insert of a row of Ann with the test id of `key` below `parent`, which must pass.
fn insert(dav: &DavApp, key: &str, parent: &str, folder: bool) -> String {
    let row = json!({ "id": test_id(key), "name": key, "is_folder": folder, "owner": dav.seeded.ann, "parent": parent });
    write(dav, &dav.seeded.ann, json!([{ "op": "insert", "collection": "drive/items", "row": row }]));
    test_id(key)
}

/// The seed id of `key` of the drive seed.
fn seeded_row(key: &str) -> String {
    ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, key).unwrap()
}

/// The id of the row of `drive/items` named `name` that Ann reads.
fn ann_row_named(dav: &DavApp, name: &str) -> String {
    let rows = dav.sync_rows(&dav.seeded.ann, "drive/items");
    let row = rows.iter().find(|row| row["name"] == name).unwrap_or_else(|| panic!("Ann has no row {name}"));
    row["id"].as_str().unwrap().to_string()
}

/// The text of the property element `local` (with the prefix `prefix`) in `xml`.
fn prop_text(xml: &str, prefix: &str, local: &str) -> Option<String> {
    let open = format!("<{prefix}:{local}>");
    xml.split(&open).nth(1).and_then(|rest| rest.split(&format!("</{prefix}:{local}>")).next()).map(str::to_string)
}

/// The `getctag` of the folder `path`, read by PROPFIND `Depth: 0`.
fn ctag(client: &DavClient, path: &str) -> String {
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:CS="http://calendarserver.org/ns/"><D:prop><CS:getctag/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", path, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    prop_text(&answer.xml(), "CS", "getctag").unwrap_or_else(|| panic!("no getctag: {}", answer.xml()))
}

/// The `getctag` and the `sync-token` property of the folder `path`, read by PROPFIND `Depth: 0`.
fn values(client: &DavClient, path: &str) -> (String, String) {
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:CS="http://calendarserver.org/ns/"><D:prop><CS:getctag/><D:sync-token/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", path, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let tag = prop_text(&xml, "CS", "getctag").unwrap_or_else(|| panic!("no getctag: {xml}"));
    (tag, prop_text(&xml, "D", "sync-token").unwrap_or_else(|| panic!("no sync-token: {xml}")))
}

/// One step of the as-user values (Task 4b): the `getctag` and the `sync-token` property of `path` for `client` before and
/// after `change`. Both move when `moves`, else both stay. Then a sync from the property token before the change gives
/// its members, and its token is the property token after it (a client that compares them is done).
fn as_user_step(client: &DavClient, path: &str, what: &str, moves: bool, change: impl FnOnce()) -> BTreeMap<String, u16> {
    let before = values(client, path);
    change();
    let after = values(client, path);
    if moves {
        assert!(after.0 != before.0 && after.1 != before.1, "{what}: the ctag and the token move: {before:?} {after:?}");
    } else {
        assert_eq!(after, before, "{what}: the ctag and the token stay");
        // A page counts only the changes that the user sees (Task 4b fix round 1, I1): no cut page names a hidden change.
        let answer = report(client, path, Some(&before.1), "1", Some(1));
        assert_eq!(answer.status, 207, "{}", shown(&answer));
        assert_eq!(token_of(&answer.xml()), after.1, "{what}: the token of a sync with nresults 1");
    }
    let (members, token) = sync(client, path, Some(&before.1));
    assert_eq!(token, values(client, path).1, "{what}: the token of the sync is the sync-token property");
    members
}

/// Y9 (Task 4b; spec 17.3; S1): Bob's `getctag` and `sync-token` of Ann's `Shared/` are computed as Bob. They stay after
/// an add, a change, a move out and a delete of a file that he cannot read ([`hide_by_name`]; Ann, the owner, reads it),
/// and a sync from the token gives no member (the red of a sync that reads with full authority is the change step). They
/// move after a change of a file that he reads, after a file that he saw becomes hidden and readable again, and after a
/// delete and a move out of a file that he saw; a sync from the token of the property before each change gives that
/// change.
#[test]
fn the_ctag_and_the_token_of_a_folder_are_the_users() {
    let dav = DavApp::start_edited(hide_by_name, &[]);
    let (ann, bob) = (dav.client(ANN), dav.client(BOB));
    let (ann_base, bob_base) = (ann_shared(&dav), bob_shared(&dav));
    let ann_id = dav.seeded.ann.clone();
    let shared = dav.seeded.shared_folder.clone();
    let (members, _) = sync(&bob, &bob_base, None);
    assert_eq!(members, expect(&bob_base, &[("a.txt", 200), ("b.txt", 200), ("c.pdf", 200)]));
    let seen = || {
        let answer = ann.send("PUT", &format!("{ann_base}seen.txt"), &[], b"seen");
        assert_eq!(answer.status, 201, "{}", shown(&answer));
    };
    assert_eq!(as_user_step(&bob, &bob_base, "a new file", true, seen), expect(&bob_base, &[("seen.txt", 200)]));

    let hidden = |key: &str| {
        let row = json!({ "id": test_id(key), "name": "hidden.txt", "is_folder": false, "owner": ann_id, "parent": shared });
        json!({ "op": "insert", "collection": "drive/items", "row": row })
    };
    let add = || write(&dav, &ann_id, json!([hidden("y9-a")]));
    assert_eq!(as_user_step(&bob, &bob_base, "an add of a hidden file", false, add), BTreeMap::new());
    let change = || update(&dav, &ann_id, &test_id("y9-a"), json!({ "updated": 1 }));
    assert_eq!(as_user_step(&bob, &bob_base, "a change of a hidden file", false, change), BTreeMap::new());
    let move_out = || update(&dav, &ann_id, &test_id("y9-a"), json!({ "parent": dav.seeded.ann_root }));
    assert_eq!(as_user_step(&bob, &bob_base, "a move out of a hidden file", false, move_out), BTreeMap::new());
    let delete = || {
        write(&dav, &ann_id, json!([hidden("y9-b")]));
        write(&dav, &ann_id, json!([{ "op": "delete", "collection": "drive/items", "id": test_id("y9-b") }]));
    };
    assert_eq!(as_user_step(&bob, &bob_base, "an add and a delete of a hidden file", false, delete), BTreeMap::new());

    // The file that changes, becomes hidden or leaves is never the newest change that Bob sees before the step (the
    // newest one would move the values also with no name for it).
    let file_a = dav.seeded.file_a.clone();
    let change = || update(&dav, &ann_id, &file_a, json!({ "updated": 2 }));
    assert_eq!(as_user_step(&bob, &bob_base, "a change", true, change), expect(&bob_base, &[("a.txt", 200)]));
    let seen_id = ann_row_named(&dav, "seen.txt");
    let hide = || update(&dav, &ann_id, &seen_id, json!({ "name": "hidden.txt" }));
    assert_eq!(as_user_step(&bob, &bob_base, "a seen file becomes hidden", true, hide), expect(&bob_base, &[("seen.txt", 404)]));
    let show = || update(&dav, &ann_id, &seen_id, json!({ "name": "seen.txt" }));
    assert_eq!(as_user_step(&bob, &bob_base, "the file becomes readable", true, show), expect(&bob_base, &[("seen.txt", 200)]));
    let delete = || write(&dav, &ann_id, json!([{ "op": "delete", "collection": "drive/items", "id": seeded_row("c.pdf") }]));
    assert_eq!(as_user_step(&bob, &bob_base, "a delete of a seen file", true, delete), expect(&bob_base, &[("c.pdf", 404)]));
    let move_out = || update(&dav, &ann_id, &seeded_row("b.txt"), json!({ "parent": null }));
    assert_eq!(as_user_step(&bob, &bob_base, "a move out of a seen file", true, move_out), expect(&bob_base, &[("b.txt", 404)]));
}

/// The status and the precondition of a refused REPORT.
fn assert_refused(answer: &DavAnswer, status: u16, precondition: &str, what: &str) {
    assert_eq!(answer.status, status, "{what}: {}", shown(answer));
    assert!(answer.xml().contains(&format!("<D:{precondition}/>")), "{what}: {}", shown(answer));
}

/// Y1 (B5): a sync with no token of `Documents/Shared/` lists its three files and gives a token, which names the
/// database of the data directory, the entry and the folder. The folder lists `sync-collection` in
/// `supported-report-set`, and its `sync-token` property is a token of the same form.
#[test]
fn a_first_sync_lists_each_member() {
    let dav = DavApp::start();
    let ann = dav.client(ANN);
    let base = ann_shared(&dav);
    let (members, token) = sync(&ann, &base, None);
    assert_eq!(members, expect(&base, &[("a.txt", 200), ("b.txt", 200), ("c.pdf", 200)]));
    let (database, entry, scope, seq) = token_parts(&token);
    assert_eq!(database, database_id(&dav), "{token}");
    assert_eq!((entry.as_str(), scope.as_str()), ("drive", dav.seeded.shared_folder.as_str()), "{token}");
    assert!(seq > 0, "{token}");
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:supported-report-set/><D:sync-token/></D:prop></D:propfind>"#;
    let answer = ann.send("PROPFIND", &base, &[("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(xml.contains("<D:supported-report><D:report><D:sync-collection/></D:report></D:supported-report>"), "{xml}");
    let property = prop_text(&xml, "D", "sync-token").unwrap_or_else(|| panic!("no sync-token property: {xml}"));
    assert_eq!(token_parts(&property).2, dav.seeded.shared_folder, "{property}");
}

/// Y2 (R-P6): after the tokens of Ann and Bob, a web update of `a.txt`, a web move of `b.txt` to Ann's root, a web delete
/// of `c.pdf`, a DAV DELETE (soft) of the folder `Old/`, and a move of `d.txt` into the new folder `Private/` (the
/// one-level rule of ruling 20 then hides it from Bob). Each sync with the old token gives `a.txt` and `Private/` as
/// changed, and `b.txt`, `c.pdf`, `d.txt` and `Old/` as 404, for each user who read them. A second sync gives no member.
/// When Ann removes Bob's share, his REPORT on the folder is 404.
#[test]
fn changes_moves_deletes_and_hidden_rows() {
    let dav = DavApp::start();
    let (ann, bob) = (dav.client(ANN), dav.client(BOB));
    let (ann_base, bob_base) = (ann_shared(&dav), bob_shared(&dav));
    let answer = ann.send("PUT", &format!("{ann_base}d.txt"), &[], b"d");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = ann.send("MKCOL", &format!("{ann_base}Old"), &[], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let (members, ann_token) = sync(&ann, &ann_base, None);
    let all = [("a.txt", 200), ("b.txt", 200), ("c.pdf", 200), ("d.txt", 200), ("Old/", 200)];
    assert_eq!(members, expect(&ann_base, &all));
    let (members, bob_token) = sync(&bob, &bob_base, None);
    assert_eq!(members, expect(&bob_base, &all));

    let shared = dav.seeded.shared_folder.clone();
    update(&dav, &dav.seeded.ann, &dav.seeded.file_a, json!({ "updated": 1 }));
    update(&dav, &dav.seeded.ann, &seeded_row("b.txt"), json!({ "parent": null }));
    write(&dav, &dav.seeded.ann, json!([{ "op": "delete", "collection": "drive/items", "id": seeded_row("c.pdf") }]));
    let answer = ann.send("DELETE", &format!("{ann_base}Old/"), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let private = insert(&dav, "Private", &shared, true);
    let d_txt = ann_row_named(&dav, "d.txt");
    update(&dav, &dav.seeded.ann, &d_txt, json!({ "parent": private }));

    let changed = [("a.txt", 200), ("Private/", 200), ("b.txt", 404), ("c.pdf", 404), ("d.txt", 404), ("Old/", 404)];
    let (members, ann_next) = sync(&ann, &ann_base, Some(&ann_token));
    assert_eq!(members, expect(&ann_base, &changed), "Ann");
    let (members, bob_next) = sync(&bob, &bob_base, Some(&bob_token));
    assert_eq!(members, expect(&bob_base, &changed), "Bob");
    assert_eq!(sync(&ann, &ann_base, Some(&ann_next)).0, BTreeMap::new(), "Ann's second sync");
    assert_eq!(sync(&bob, &bob_base, Some(&bob_next)).0, BTreeMap::new(), "Bob's second sync");

    write(&dav, &dav.seeded.ann, json!([{ "op": "delete", "collection": "drive/shares", "id": seeded_row("shared-bob") }]));
    let answer = report(&bob, &bob_base, Some(&bob_next), "1", None);
    assert_eq!(answer.status, 404, "{}", shown(&answer));
}

/// A copy whose read rule of `drive/items` hides a row named `hidden.txt` from a user who reads it through the share of
/// its folder (the owner still reads it).
fn hide_by_name(app: &Path) {
    let file = app.join("packages/drive/schema.ts");
    let text = std::fs::read_to_string(&file).unwrap();
    let from = "exists(shares, (share) => and(eq(share.item, item.parent), eq(share.user, user.id)))\n";
    let to = "and(ne(item.name, 'hidden.txt'), exists(shares, (share) => and(eq(share.item, item.parent), eq(share.user, user.id))))\n";
    assert_eq!(text.matches(from).count(), 1, "the read rule of the parent share is not in schema.ts");
    let text = text.replace(from, to).replacen("isNull, or,", "isNull, ne, or,", 1);
    assert!(text.contains("isNull, ne, or,"), "the import of schema.ts changed");
    std::fs::write(&file, text).unwrap();
}

/// Y7 [Security]: a row that stays in the folder but that the read rule hides from Bob is not a changed member for him:
/// each changed row is read again as the user. Ann renames `a.txt` to `hidden.txt`: Ann gets `hidden.txt` as changed and
/// `a.txt` as 404; Bob gets only `a.txt` as 404, with no name or property of the hidden row.
#[test]
fn a_row_that_the_rule_hides_is_gone() {
    let dav = DavApp::start_edited(hide_by_name, &[]);
    let (ann, bob) = (dav.client(ANN), dav.client(BOB));
    let (ann_base, bob_base) = (ann_shared(&dav), bob_shared(&dav));
    let (_, ann_token) = sync(&ann, &ann_base, None);
    let (_, bob_token) = sync(&bob, &bob_base, None);
    update(&dav, &dav.seeded.ann, &dav.seeded.file_a, json!({ "name": "hidden.txt" }));
    let (ann_members, _) = sync(&ann, &ann_base, Some(&ann_token));
    assert_eq!(ann_members, expect(&ann_base, &[("hidden.txt", 200), ("a.txt", 404)]), "Ann");
    let answer = report(&bob, &bob_base, Some(&bob_token), "1", None);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(members(&answer.xml()), expect(&bob_base, &[("a.txt", 404)]), "Bob");
    assert!(!answer.xml().contains("hidden"), "{}", answer.xml());
}

/// Y8 (the staging mark of Task 9): the server stops in the middle of a COPY of `Shared/` to `Documents/Copy/` (the test
/// seam of the binary ends the COPY after 1 step). The staged root row of the copy is in the scope of `Documents/`, with
/// the staging mark: a sync of `Documents/` does not list it.
#[test]
fn a_staged_copy_is_not_a_member() {
    let dav = DavApp::start_env(|_| {}, &[("FERROBASE_TEST_DAV_COPY_STEPS", "1")]);
    let ann = dav.client(ANN);
    let documents = format!("/dav/files/{}/drive/Documents/", dav.seeded.ann);
    let (members, token) = sync(&ann, &documents, None);
    assert_eq!(members, expect(&documents, &[("Shared/", 200)]));
    let answer = ann.send("COPY", &ann_shared(&dav), &[("Destination", &format!("{documents}Copy/"))], b"");
    assert_eq!(answer.status, 503, "a stop in the middle of the COPY: {}", shown(&answer));
    let rows = dav.sync_rows(&dav.seeded.ann, "drive/items");
    let staged = rows.iter().filter(|row| row["name"] == "Copy").count();
    assert_eq!(staged, 1, "the root row of the copy is staged: {rows:?}");
    assert_eq!(sync(&ann, &documents, Some(&token)).0, BTreeMap::new());
}

/// Y3 (B7; fix round 1, I1 and M1): a token of another folder, of another entry, a malformed token, a token of another
/// database, a token below the horizon (seq 0) and a token above the newest number of the database are 403
/// `valid-sync-token`. A token at the horizon passes: the first watch starts at the sequence number of its start (dav-1b
/// ruling 16), so the token of a first sync with no commit after the start is at the horizon, and it misses nothing. The
/// horizon rule itself has the crate test `sync_token.rs` too (B7: this binary has no route that moves the clock of the
/// trim).
#[test]
fn old_and_foreign_tokens_are_refused() {
    let dav = DavApp::start();
    let ann = dav.client(ANN);
    let base = ann_shared(&dav);
    let (_, token) = sync(&ann, &base, None);
    let answer = report(&ann, &base, Some(&token), "1", None);
    assert_eq!(answer.status, 207, "a token at the horizon passes: {}", shown(&answer));
    assert_eq!(members(&answer.xml()), BTreeMap::new());
    let (_, other_folder) = sync(&ann, &format!("/dav/files/{}/drive/Documents/", dav.seeded.ann), None);
    let (database, entry, scope, seq) = token_parts(&token);
    let form = |database: u64, entry: &str, scope: &str, seq: u64| format!("urn:ferrobase:dav:sync:{database}:{entry}:{scope}:{seq}");
    assert_eq!(form(database, &entry, &scope, seq), token);
    let refused = [
        ("another folder", other_folder),
        ("another entry", form(database, "photos", &scope, seq)),
        ("malformed", "urn:ferrobase:dav:sync:x".to_string()),
        ("not a number", format!("urn:ferrobase:dav:sync:{database}:{entry}:{scope}:x")),
        ("another database", form(database.wrapping_add(1), &entry, &scope, seq)),
        ("below the horizon", form(database, &entry, &scope, 0)),
        ("above the newest number", form(database, &entry, &scope, seq + 1_000_000)),
    ];
    for (what, bad) in refused {
        assert_refused(&report(&ann, &base, Some(&bad), "1", None), 403, "valid-sync-token", what);
    }
    assert_eq!(report(&ann, &base, Some(&token), "1", None).status, 207, "the good token passes");
}

/// Y9 (fix round 1, I2): with `maxTreeItems=2`, a first sync of `Shared/` (3 members) is 507 with
/// `number-of-matches-within-limits` and no token: the answer never claims a full list that it is not (RFC 6578 3.8: the
/// client can list the folder by PROPFIND). A first sync of `Documents/` (1 member) passes.
#[test]
fn a_first_sync_over_max_tree_items_is_507() {
    let dav = DavApp::start_with(&["pkg.dav.maxTreeItems=2"]);
    let ann = dav.client(ANN);
    let answer = report(&ann, &ann_shared(&dav), None, "1", None);
    assert_refused(&answer, 507, "number-of-matches-within-limits", "a first sync over maxTreeItems");
    assert!(!answer.xml().contains("sync-token"), "{}", answer.xml());
    let documents = format!("/dav/files/{}/drive/Documents/", dav.seeded.ann);
    let (members, _) = sync(&ann, &documents, None);
    assert_eq!(members, expect(&documents, &[("Shared/", 200)]));
}

/// Y4: five changes in five commits and `nresults` 2: each answer has 2 members, a 507 `response` for the folder and a
/// token, and the next sync with that token gives the next members; the last answer has no 507.
#[test]
fn limit_cuts_with_507() {
    let dav = DavApp::start();
    let ann = dav.client(ANN);
    let base = ann_shared(&dav);
    let (_, mut token) = sync(&ann, &base, None);
    let names: Vec<String> = (0..5).map(|index| format!("n{index}.txt")).collect();
    for name in &names {
        insert(&dav, name, &dav.seeded.shared_folder, false);
    }
    let mut seen = Vec::new();
    for (page, want) in [(0, 2), (1, 2), (2, 1)] {
        let answer = report(&ann, &base, Some(&token), "1", Some(2));
        assert_eq!(answer.status, 207, "page {page}: {}", shown(&answer));
        let mut members = members(&answer.xml());
        let cut = members.remove(&base);
        assert_eq!(cut, (page < 2).then_some(507), "page {page}: {}", answer.xml());
        if page < 2 {
            assert!(answer.xml().contains("<D:number-of-matches-within-limits/>"), "{}", answer.xml());
        }
        assert_eq!(members.len(), want, "page {page}: {}", answer.xml());
        assert!(members.values().all(|status| *status == 200), "page {page}: {}", answer.xml());
        seen.extend(members.into_keys());
        token = token_of(&answer.xml());
    }
    let expected: Vec<String> = names.iter().map(|name| format!("{base}{name}")).collect();
    assert_eq!(seen, expected, "each change one time, in commit order");
}

/// Y5 (ruling 12): the root folder of the entry does not sync (403 `supported-report`) and lists no report; a folder
/// does not sync at level `infinite` (403 `sync-traversal-supported`).
#[test]
fn roots_do_not_sync() {
    let dav = DavApp::start();
    let ann = dav.client(ANN);
    let root = format!("/dav/files/{}/drive/", dav.seeded.ann);
    assert_refused(&report(&ann, &root, None, "1", None), 403, "supported-report", "the entry root");
    assert_refused(&report(&ann, &format!("/dav/files/{}/", dav.seeded.ann), None, "1", None), 403, "supported-report", "the home");
    assert_refused(&report(&ann, &ann_shared(&dav), None, "infinite", None), 403, "sync-traversal-supported", "infinite");
    let body =
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:supported-report-set/></D:prop></D:propfind>"#;
    let answer = ann.send("PROPFIND", &root, &[("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(answer.xml().contains("<D:supported-report-set/>"), "{}", answer.xml());
}

/// Fix A: a migration with only SQL changes rows with no sequence number (a raw UPDATE keeps the old `_seq`, a raw INSERT
/// writes `_seq` 0). After it, the old token is 403 `valid-sync-token` (the horizon rose), a first sync lists the raw row
/// beside the other members, and the ctag changes. The database id stays: there is no data step.
#[test]
fn an_sql_only_migration_refuses_old_tokens_and_lists_raw_rows() {
    let dav = DavApp::start();
    let ann = dav.client(ANN);
    let base = ann_shared(&dav);
    let (_, token) = sync(&ann, &base, None);
    let first_ctag = ctag(&ann, &base);
    let database = database_id(&dav);
    let (file_a, raw, owner, folder) = (&dav.seeded.file_a, test_id("raw.txt"), &dav.seeded.ann, &dav.seeded.shared_folder);
    let migration = format!(
        "-- ferrobase migration, format 1\n-- up\nUPDATE drive_items SET name = 'renamed.txt' WHERE id = '{file_a}';\n\
         INSERT INTO drive_items (id, is_folder, name, owner, parent) VALUES ('{raw}', 0, 'raw.txt', '{owner}', '{folder}');\n\
         -- down\nDELETE FROM drive_items WHERE id = '{raw}';\nUPDATE drive_items SET name = 'a.txt' WHERE id = '{file_a}';\n"
    );
    std::fs::write(dav.app.path().join("packages/drive/migrations/0002_raw.sql"), migration).unwrap();
    let dav = dav.restart(&[]);
    let ann = dav.client(ANN);
    assert_refused(&report(&ann, &base, Some(&token), "1", None), 403, "valid-sync-token", "a token from before the migration");
    let (members, _) = sync(&ann, &base, None);
    assert_eq!(members, expect(&base, &[("renamed.txt", 200), ("b.txt", 200), ("c.pdf", 200), ("raw.txt", 200)]));
    assert_ne!(ctag(&ann, &base), first_ctag, "the ctag after the migration");
    assert_eq!(database_id(&dav), database, "the database id stays");
}

/// Y6 (spec 17.3): the `getctag` of `Shared/` changes after an update of a child, after a departure and after a change of
/// the folder row itself, and not after a change in another folder. Ann lists the folder first (`PROPFIND` with
/// `Depth: 1`): a departure moves the ctag of a user who got the row from a listing (Task 4b fix round 1, I3).
#[test]
fn ctag_moves_with_each_change() {
    let (dav, log) = DavApp::start_names_logged(|_| {});
    let ann = dav.client(ANN);
    let base = ann_shared(&dav);
    let body = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:getetag/></D:prop></D:propfind>"#;
    let listing = ann.send("PROPFIND", &base, &[("Depth", "1"), ("Content-Type", "application/xml")], body.as_bytes());
    assert!(listing.status == 207 && listing.xml().contains(&format!("{base}b.txt")), "{}", shown(&listing));
    assert_eq!(log.names_done()["fields"]["written"], json!(3), "the listing keeps its names");
    let first = ctag(&ann, &base);
    let (database, _) = first.split_once('-').unwrap_or_else(|| panic!("not a ctag: {first}"));
    assert_eq!(database.parse::<u64>().unwrap(), database_id(&dav), "{first}");
    update(&dav, &dav.seeded.ann, &dav.seeded.file_a, json!({ "updated": 1 }));
    let after_update = ctag(&ann, &base);
    assert_ne!(after_update, first, "an update of a child");
    update(&dav, &dav.seeded.ann, &seeded_row("b.txt"), json!({ "parent": null }));
    let after_departure = ctag(&ann, &base);
    assert_ne!(after_departure, after_update, "a departure");
    insert(&dav, "else.txt", &dav.seeded.ann_root, false);
    assert_eq!(ctag(&ann, &base), after_departure, "a change in another folder");
    update(&dav, &dav.seeded.ann, &dav.seeded.shared_folder, json!({ "updated": 1 }));
    assert_ne!(ctag(&ann, &base), after_departure, "a change of the folder row");
}
