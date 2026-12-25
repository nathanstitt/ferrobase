//! GET with ranges, streamed PUT, DELETE and MKCOL of files through the rules and the hooks (plan dav-2, Task 8, F1-F10;
//! DAV spec sections 9.5, 13.2, 13.3, 16.4 and 20.1; plan rulings 13, 15 and 16; the coordinator rulings of Task 8).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer, a frame of a sync socket or the
//! end of a process. No password and no `Authorization` header goes into a failure message: each assert names a status,
//! a header of the answer or a body of the answer.
#![cfg(unix)]
use crate::common;
use crate::dav_support;

use std::collections::BTreeMap;
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};
use sha2::Digest as _;

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const CARL: &str = "carl@example.test";

/// The environment variable of the test seam of the binary that ends each walk below a deleted folder after this count
/// of steps, as a stop of the server in the middle of the walk does.
const WALK_STEPS: &str = "FERROBASE_TEST_DAV_WALK_STEPS";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The ETag of a file of `bytes` (spec 16.4 and the ETag ruling of Task 10): the quoted first 32 hex characters of the
/// SHA-256, 34 characters in all.
fn etag_of(bytes: &[u8]) -> String {
    let hash: String = sha2::Sha256::digest(bytes).iter().take(16).map(|byte| format!("{byte:02x}")).collect();
    let etag = format!("\"{hash}\"");
    assert_eq!(etag.len(), 34);
    etag
}

/// `text` of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// A copy whose `drive` package starts no `drive-mark` job: the marks below a folder that DAV deletes come from `dav`
/// alone.
fn without_the_drive_job(app: &Path) {
    replace_in(
        app,
        "packages/drive/server/index.ts",
        "await jobs.enqueue('drive-mark', { folder: record.id, from, after: null })",
        "void from",
    );
}

/// A `PROPFIND` of `path` with `Depth: 0` and an empty body.
fn propfind(client: &DavClient, path: &str) -> DavAnswer {
    client.send("PROPFIND", path, &[("Depth", "0")], b"")
}

/// A `PUT` of `body` to `path` with the extra headers `headers`.
fn put(client: &DavClient, path: &str, headers: &[(&str, &str)], body: &[u8]) -> DavAnswer {
    client.send("PUT", path, headers, body)
}

/// A `GET` of `path` with the extra headers `headers`.
fn get(client: &DavClient, path: &str, headers: &[(&str, &str)]) -> DavAnswer {
    client.send("GET", path, headers, b"")
}

/// The path of Ann's `Documents` folder (no end slash).
fn docs(dav: &DavApp) -> String {
    format!("/dav/files/{}/drive/Documents", dav.seeded.ann)
}

/// The rows of `drive/items` that `user_id` reads, by name (a name of two rows gives the last of them).
fn rows_by_name(dav: &DavApp, user_id: &str) -> BTreeMap<String, Value> {
    dav.sync_rows(user_id, "drive/items").into_iter().map(|row| (row["name"].as_str().unwrap_or_default().to_string(), row)).collect()
}

/// The seed id of `key` of the drive seed.
fn seeded_row(key: &str) -> String {
    ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, key).unwrap()
}

/// A row of `drive/items` of Ann with the test id of `key`, below `parent` (none for a root row).
fn ann_row(dav: &DavApp, key: &str, parent: Option<&str>, folder: bool) -> Value {
    json!({ "id": test_id(key), "name": key, "is_folder": folder, "owner": dav.seeded.ann, "parent": parent })
}

/// Inserts `rows` into `drive/items` as `user_id`, 50 rows in each write; each write must pass.
fn insert_rows(dav: &DavApp, user_id: &str, rows: Vec<Value>) {
    for chunk in rows.chunks(50) {
        let ops: Vec<Value> = chunk.iter().map(|row| json!({ "op": "insert", "collection": "drive/items", "row": row })).collect();
        let answer = dav.sync_write(user_id, Value::from(ops));
        assert!(answer["error"].is_null(), "an insert failed: {answer}");
    }
}

/// An update of one field of one row of `drive/items` by Ann, which must pass.
fn ann_sets(dav: &DavApp, id: &str, field: &str, value: Value) {
    let ops = json!([{ "op": "update", "collection": "drive/items", "id": id, "set": { field: value } }]);
    let answer = dav.sync_write(&dav.seeded.ann, ops);
    assert!(answer["error"].is_null(), "the write of {field} on {id} failed: {answer}");
}

/// The `trashed_at` of each row of `drive/items` that Ann reads, by id, at the first moment that `done` holds for them.
fn marks_when(dav: &DavApp, done: impl Fn(&BTreeMap<String, Value>) -> bool) -> BTreeMap<String, Value> {
    let marks_of = |rows: &BTreeMap<String, Value>| -> BTreeMap<String, Value> {
        rows.iter().map(|(id, row)| (id.clone(), row["trashed_at"].clone())).collect()
    };
    marks_of(&dav.sync_rows_until(&dav.seeded.ann, "drive/items", |rows| done(&marks_of(rows))))
}

/// The `F:error-id` of an error body.
fn error_id(xml: &str) -> Option<String> {
    xml.split("<F:error-id>").nth(1)?.split("</F:error-id>").next().map(str::to_string)
}

/// F1: Ann PUTs `new.txt` (12 bytes) in `Documents/`: 201 with the ETag of its bytes; a GET gives the bytes, the same
/// ETag and the headers of a file; a HEAD has `Content-Length` 12 and no body; a second PUT is 204 with a new ETag; the
/// web app (Ann's sync read) sees the row with `file` set. A GET of a folder gives an HTML list of its members.
#[test]
fn put_get_round_trips() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let path = format!("{}/new.txt", docs(&dav));
    let answer = put(&client, &path, &[("Content-Type", "text/plain")], b"hello world!");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let first = etag_of(b"hello world!");
    assert_eq!(answer.header("ETag"), Some(first.as_str()));

    let answer = get(&client, &path, &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    assert_eq!(answer.body, b"hello world!");
    assert_eq!(answer.header("ETag"), Some(first.as_str()));
    assert_eq!(answer.header("Content-Length"), Some("12"));
    assert_eq!(answer.header("Content-Type"), Some("text/plain"));
    assert_eq!(answer.header("Accept-Ranges"), Some("bytes"));
    assert!(answer.header("Last-Modified").is_some_and(|date| date.ends_with(" GMT")), "{:?}", answer.headers);

    let answer = client.send("HEAD", &path, &[], b"");
    assert_eq!(answer.status, 200);
    assert_eq!(answer.header("Content-Length"), Some("12"));
    assert_eq!(answer.header("ETag"), Some(first.as_str()));
    assert!(answer.body.is_empty(), "a HEAD has no body");

    let answer = put(&client, &path, &[("Content-Type", "text/plain")], b"second text");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let second = etag_of(b"second text");
    assert_eq!(answer.header("ETag"), Some(second.as_str()));
    assert_eq!(get(&client, &path, &[]).body, b"second text");

    let rows = rows_by_name(&dav, &dav.seeded.ann);
    let row = &rows["new.txt"];
    assert_eq!(row["parent"], Value::from(dav.seeded.ann_root.as_str()), "{row}");
    assert_eq!(row["owner"], Value::from(dav.seeded.ann.as_str()), "{row}");
    assert!(row["file"].as_str().is_some_and(|file| file.len() == 26), "the row names its file: {row}");

    let answer = get(&client, &format!("{}/", docs(&dav)), &[]);
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    assert!(answer.header("Content-Type").is_some_and(|kind| kind.starts_with("text/html")), "{:?}", answer.headers);
    let page = answer.xml();
    assert!(page.contains("Shared") && page.contains("new.txt"), "{page}");
}

/// F2 (B4): an 8 MiB PUT streams to the files service: the bytes that the server held at one time stay below 1 MiB (the
/// test-support line `dav_put_streamed` of the binary), and a GET gives the whole body back.
#[test]
fn a_big_put_streams() {
    let (dav, log) = DavApp::start_logged(|_| {});
    let client = dav.client(ANN);
    let path = format!("{}/big.bin", docs(&dav));
    let body: Vec<u8> = (0..8 * 1024 * 1024_u32).map(|index| u8::try_from(index % 251).unwrap()).collect();
    let answer = put(&client, &path, &[("Content-Type", "application/octet-stream")], &body);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = get(&client, &path, &[]);
    assert_eq!(answer.body.len(), body.len());
    assert_eq!(answer.header("ETag"), Some(etag_of(&body).as_str()));
    let lines = log.stop(dav);
    let streamed: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_put_streamed").collect();
    assert_eq!(streamed.len(), 1, "{streamed:?}");
    assert_eq!(streamed[0]["fields"]["bytes"], 8 * 1024 * 1024, "{}", streamed[0]);
    let peak = streamed[0]["fields"]["peak_bytes"].as_u64().unwrap();
    assert!(peak > 0 && peak < 1024 * 1024, "the peak of held bytes is {peak}");
}

/// A `dav.hooks` entry of `drive` for F3: it throws for `boom.txt`, refuses `refuse.txt` with 507, and sets the mapped
/// column `updated` for `mapped.txt`.
const HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    const name = input.set ? input.set.name : undefined\n\
    if (name === 'boom.txt') throw new Error('the hook fails')\n\
    if (name === 'refuse.txt') return { refuse: { status: 507, reason: 'over quota' } }\n\
    if (name === 'mapped.txt') return { ok: true, set: { updated: 1 } }\n\
    return { ok: true }\n\
})\n";

/// F3 (spec 9.5, owner decision 8): a hook that throws on `beforeWrite` is 500 with an error id, the log has one
/// `dav_hook_failed` line with the same id, and no row is written; a hook that refuses with 507 is 507
/// `dav_hook_refused` with its reason; a hook that sets the mapped column `updated` (the entry's `modified`) is 500. The
/// test package has no unmapped column, so the twin is a name that the hook takes (201).
#[test]
fn a_throwing_hook_is_500_and_writes_nothing() {
    let (dav, log) = DavApp::start_logged(|app| {
        let path = app.join("packages/drive/server/index.ts");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text + HOOK).unwrap();
    });
    let client = dav.client(ANN);
    let answer = put(&client, &format!("{}/boom.txt", docs(&dav)), &[], b"boom");
    assert_eq!(answer.status, 500, "{}", shown(&answer));
    let id = error_id(&answer.xml()).unwrap_or_else(|| panic!("no error id: {}", shown(&answer)));
    assert!(answer.xml().contains("<F:code>dav_hook_failed</F:code>"), "{}", shown(&answer));

    let answer = put(&client, &format!("{}/refuse.txt", docs(&dav)), &[], b"full");
    assert_eq!(answer.status, 507, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(xml.contains("<F:code>dav_hook_refused</F:code>") && xml.contains("<F:reason>over quota</F:reason>"), "{xml}");

    let answer = put(&client, &format!("{}/mapped.txt", docs(&dav)), &[], b"mapped");
    assert_eq!(answer.status, 500, "{}", shown(&answer));

    let answer = put(&client, &format!("{}/fine.txt", docs(&dav)), &[], b"fine");
    assert_eq!(answer.status, 201, "{}", shown(&answer));

    let rows = rows_by_name(&dav, &dav.seeded.ann);
    for name in ["boom.txt", "refuse.txt", "mapped.txt"] {
        assert!(!rows.contains_key(name), "no row {name}");
    }
    assert!(rows.contains_key("fine.txt"));
    let lines = log.stop(dav);
    let failed: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_hook_failed").collect();
    assert_eq!(failed.len(), 2, "one line for boom.txt and one for mapped.txt: {failed:?}");
    assert_eq!(failed[0]["fields"]["error_id"], Value::from(id.as_str()), "{}", failed[0]);
}

/// F4 (RFC 9110 section 13.1): `If-None-Match: *` on a file that exists is 412; `If-Match` with the old ETag after another
/// write is 412; with the current ETag it is 204. `If-Match: *` on a new name is 412.
#[test]
fn conditional_put() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let path = format!("{}/Shared/a.txt", docs(&dav));
    let old = get(&client, &path, &[]).header("ETag").unwrap().to_string();
    let answer = put(&client, &path, &[("If-None-Match", "*")], b"x");
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    let answer = put(&client, &path, &[("If-Match", &old)], b"one");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let current = answer.header("ETag").unwrap().to_string();
    let answer = put(&client, &path, &[("If-Match", &old)], b"two");
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    assert_eq!(get(&client, &path, &[]).body, b"one", "a refused PUT writes nothing");
    let answer = put(&client, &path, &[("If-Match", &current)], b"two");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = put(&client, &format!("{}/Shared/none.txt", docs(&dav)), &[("If-Match", "*")], b"x");
    assert_eq!(answer.status, 412, "{}", shown(&answer));
}

/// F5 (fact M14): a copy whose file field has `maxBytes: 300` (the seed files are smaller): a PUT of 301 bytes is 413
/// and writes no row; a PUT of 300 bytes is 201. The binary has no seam of a full store, so the `NoSpace` arm (507) is
/// checked by reading.
#[test]
fn limits_and_space() {
    let dav = DavApp::start_edited(
        |app| replace_in(app, "packages/drive/schema.ts", "file({ maxBytes: 1073741824 })", "file({ maxBytes: 300 })"),
        &[],
    );
    let client = dav.client(ANN);
    let answer = put(&client, &format!("{}/over.txt", docs(&dav)), &[], &[b'x'; 301]);
    assert_eq!(answer.status, 413, "{}", shown(&answer));
    let answer = put(&client, &format!("{}/at.txt", docs(&dav)), &[], &[b'x'; 300]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_name(&dav, &dav.seeded.ann);
    assert!(!rows.contains_key("over.txt") && rows.contains_key("at.txt"));
}

/// F6 (spec 12, 20.1): Bob, a reader of `Shared`, is 403 `need-privileges` for a PUT, a DELETE and a MKCOL there; Carl,
/// who reads nothing, is 404 on the paths of Ann and of Bob. The twin: a `writer` share lets Carl write `a.txt` (204).
#[test]
fn shared_reader_cannot_write() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let bob = dav.client(BOB);
    let bob_file = format!("/dav/files/{}/drive/Shared/a.txt", seeded.bob);
    for answer in [
        put(&bob, &bob_file, &[], b"bob"),
        bob.send("DELETE", &bob_file, &[], b""),
        bob.send("MKCOL", &format!("/dav/files/{}/drive/Shared/New/", seeded.bob), &[], b""),
        put(&bob, &format!("/dav/files/{}/drive/Shared/new.txt", seeded.bob), &[], b"bob"),
    ] {
        assert_eq!(answer.status, 403, "{}", shown(&answer));
        assert!(answer.xml().contains("<D:need-privileges/>"), "{}", shown(&answer));
    }
    let carl = dav.client(CARL);
    for path in [format!("{}/Shared/a.txt", docs(&dav)), bob_file.clone()] {
        assert_eq!(put(&carl, &path, &[], b"carl").status, 404, "{path}");
        assert_eq!(carl.send("DELETE", &path, &[], b"").status, 404, "{path}");
    }
    let file = get(&dav.client(ANN), &format!("{}/Shared/a.txt", docs(&dav)), &[]);
    assert_eq!(file.status, 200, "the file is unchanged and still there");
    assert_ne!(file.body, b"bob");

    let share = json!({ "id": test_id("carl-writes"), "item": seeded.shared_folder, "user": seeded.carl, "role": "writer" });
    let answer = dav.sync_write(&seeded.ann, json!([{ "op": "insert", "collection": "drive/shares", "row": share }]));
    assert!(answer["error"].is_null(), "{answer}");
    let answer = put(&carl, &format!("/dav/files/{}/drive/Shared/a.txt", seeded.carl), &[], b"carl");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
}

/// F7 (plan ruling 13, the coordinator rulings of Task 8): on a copy with no `drive-mark` job, Ann's DELETE of `c.pdf`
/// sets its `trashed_at` and a GET is then 404. Her DELETE of `Documents/Shared/` sets one `trashed_at` value on the
/// folder and on each row below it. Bob's PROPFIND of his share root and of `a.txt` by its path are 404 at once. The rows
/// with an empty `trashed_at` (the query of the web screen) of Ann and of Bob hold no row of the subtree.
#[test]
fn delete_and_soft_delete() {
    let dav = DavApp::start_edited(without_the_drive_job, &[]);
    let seeded = &dav.seeded;
    let client = dav.client(ANN);
    let c_pdf = format!("{}/Shared/c.pdf", docs(&dav));
    let answer = client.send("DELETE", &c_pdf, &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(get(&client, &c_pdf, &[]).status, 404);
    let rows = rows_by_name(&dav, &seeded.ann);
    assert!(rows["c.pdf"]["trashed_at"].is_i64(), "{}", rows["c.pdf"]);

    let answer = client.send("DELETE", &format!("{}/Shared/", docs(&dav)), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let bob = dav.client(BOB);
    assert_eq!(propfind(&bob, &format!("/dav/files/{}/drive/Shared/", seeded.bob)).status, 404);
    assert_eq!(propfind(&bob, &format!("/dav/files/{}/drive/Shared/a.txt", seeded.bob)).status, 404);
    assert_eq!(propfind(&client, &format!("{}/Shared/", docs(&dav))).status, 404);

    let below = [seeded_row("a.txt"), seeded_row("b.txt")];
    let marks = marks_when(&dav, |marks| below.iter().all(|id| marks.get(id).is_some_and(Value::is_i64)));
    let mark = &marks[&seeded.shared_folder];
    assert!(mark.is_i64(), "{marks:?}");
    for id in &below {
        assert_eq!(&marks[id], mark, "one mark for the folder and the rows below it: {marks:?}");
    }
    let subtree = [seeded.shared_folder.clone(), seeded_row("a.txt"), seeded_row("b.txt"), seeded_row("c.pdf")];
    for user in [&seeded.ann, &seeded.bob] {
        let shown_rows: Vec<Value> = dav.sync_rows(user, "drive/items").into_iter().filter(|row| row["trashed_at"].is_null()).collect();
        let ids: Vec<&str> = shown_rows.iter().filter_map(|row| row["id"].as_str()).collect();
        assert!(subtree.iter().all(|id| !ids.contains(&id.as_str())), "{user}: {ids:?}");
    }
}

/// F7 (hard delete): a copy with no `deletedAt`: Ann's DELETE of `Documents/Shared/` deletes the folder and each row
/// below it (the schema's cascade); a file DELETE deletes its row.
#[test]
fn a_delete_with_no_soft_delete_column_deletes_the_rows() {
    let dav = DavApp::start_edited(|app| replace_in(app, "packages/drive/server/index.ts", "deletedAt: 'trashed_at',", ""), &[]);
    let seeded = &dav.seeded;
    let client = dav.client(ANN);
    let answer = put(&client, &format!("{}/loose.txt", docs(&dav)), &[], b"loose");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = client.send("DELETE", &format!("{}/loose.txt", docs(&dav)), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = client.send("DELETE", &format!("{}/Shared/", docs(&dav)), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(propfind(&client, &format!("{}/Shared/", docs(&dav))).status, 404);
    let rows = rows_by_name(&dav, &seeded.ann);
    for name in ["loose.txt", "Shared", "a.txt", "b.txt", "c.pdf"] {
        assert!(!rows.contains_key(name), "{name} is deleted: {rows:?}");
    }
    assert!(rows.contains_key("Documents"));
}

/// F7 (the coordinator rulings of Task 8): a copy with no `deletedAt` and `onDelete: 'setNull'` on `parent` (no cascade):
/// Ann's DELETE of `Documents/Shared/` answers 204, and the walk deletes the rows below and then the folder. No row
/// below becomes a root (a delete of the folder first would give its rows an empty parent).
#[test]
fn a_delete_with_no_cascade_deletes_the_rows_below_first() {
    let dav = DavApp::start_edited(
        |app| {
            replace_in(app, "packages/drive/server/index.ts", "deletedAt: 'trashed_at',", "");
            replace_in(
                app,
                "packages/drive/schema.ts",
                "parent: relation('items', { onDelete: 'cascade' })",
                "parent: relation('items', { onDelete: 'setNull' })",
            );
            replace_in(
                app,
                "packages/drive/migrations/0001_init.sql",
                "\"parent\" TEXT REFERENCES \"drive_items\"(\"id\") ON DELETE CASCADE",
                "\"parent\" TEXT REFERENCES \"drive_items\"(\"id\") ON DELETE SET NULL",
            );
        },
        &[],
    );
    let seeded = &dav.seeded;
    let client = dav.client(ANN);
    let answer = client.send("DELETE", &format!("{}/Shared/", docs(&dav)), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let subtree = [seeded.shared_folder.clone(), seeded_row("a.txt"), seeded_row("b.txt"), seeded_row("c.pdf")];
    let rows = dav.sync_rows_until(&seeded.ann, "drive/items", |rows| subtree.iter().all(|id| !rows.contains_key(id)));
    assert!(rows.contains_key(&seeded.ann_root), "{rows:?}");
    assert!(
        rows.values().all(|row| row["parent"].is_string() || row["name"] == "Documents" || row["name"] == "Bob files"),
        "no new root: {rows:?}"
    );
    assert_eq!(propfind(&client, &format!("{}/Shared/", docs(&dav))).status, 404);
}

/// F7 (the coordinator rulings of Task 8): a folder of 250 rows (two levels, more than one step of the walk) goes to the
/// trash through one DAV DELETE, which answers 204 at once: the walk below it is durable. The server stops after the
/// first step of the walk (the test seam of the binary); a start with no step shows the walk in the middle (some rows
/// marked, not all); the next start ends the walk, and each of the 250 rows has the folder's mark.
#[test]
fn a_restart_in_the_middle_of_the_walk_marks_every_row() {
    let dav = DavApp::start_env(without_the_drive_job, &[(WALK_STEPS, "1")]);
    let ann = dav.seeded.ann.clone();
    let root = test_id("big");
    let middle = test_id("big-sub");
    let mut rows = vec![ann_row(&dav, "big", None, true), ann_row(&dav, "big-sub", Some(&root), true)];
    rows.extend((0..130).map(|index| ann_row(&dav, &format!("b-{index}"), Some(&root), false)));
    rows.extend((0..118).map(|index| ann_row(&dav, &format!("bs-{index}"), Some(&middle), false)));
    assert_eq!(rows.len(), 250);
    let tree: Vec<String> = rows.iter().map(|row| row["id"].as_str().unwrap().to_string()).collect();
    insert_rows(&dav, &ann, rows);

    let answer = dav.client(ANN).send("DELETE", &format!("/dav/files/{ann}/drive/big/"), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let dav = dav.restart(&[(WALK_STEPS, "0")]);
    let marks: BTreeMap<String, Value> = dav
        .sync_rows(&ann, "drive/items")
        .into_iter()
        .map(|row| (row["id"].as_str().unwrap().to_string(), row["trashed_at"].clone()))
        .collect();
    let mark = marks[&root].clone();
    assert!(mark.is_i64(), "the request marks the folder: {mark}");
    let marked = tree.iter().filter(|id| marks[*id] == mark).count();
    assert!(marked < tree.len(), "the walk is in the middle: {marked} of {} rows", tree.len());

    let dav = dav.restart(&[]);
    marks_when(&dav, |marks| tree.iter().all(|id| marks.get(id) == Some(&mark)));
}

/// Core spec 6a: the walk of a user who is deleted before it ends is dropped at the next start, not run with the row of
/// the deleted user (no role, `disabled` true). The server does no step of Ann's walk below `Documents/Shared/` (the test
/// seam); the delete of Ann keeps her row as deleted; the next start drops the walk. The twin, a walk of a live user that
/// runs to the end after a start: `a_restart_in_the_middle_of_the_walk_marks_every_row`.
#[test]
fn the_walk_of_a_deleted_user_is_dropped() {
    let dav = DavApp::start_env(without_the_drive_job, &[(WALK_STEPS, "0")]);
    let answer = dav.client(ANN).send("DELETE", &format!("{}/Shared/", docs(&dav)), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let deleted = common::auth_json(dav.data.path(), &["delete-user", "--user", &dav.seeded.ann], "");
    assert_eq!(deleted["ok"], true, "{deleted}");
    let (dav, log) = dav.restart_logged(&[]);
    let line = log.first_of(&["dav_walk_dropped", "dav_walk_done"]);
    assert_eq!(line["fields"]["event"], "dav_walk_dropped", "{line}");
    assert!(line["fields"]["message"].as_str().is_some_and(|message| message.contains("the user of a walk")), "{line}");
    let lines = log.stop(dav);
    assert!(lines.iter().all(|line| line["fields"]["event"] != "dav_walk_done"), "no walk ran: {lines:?}");
}

/// F7b (plan ruling 13): Ann's sync write of `trashed_at` on `Documents/Shared` (the web path) marks each row below it
/// through the example's job, and each DAV path below it is 404 for Ann and Bob. A sync write that clears the mark makes
/// each row visible again through DAV. A row that was trashed before with another time stays 404.
#[test]
fn a_web_trash_hides_the_subtree_and_a_restore_brings_it_back() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let b_txt = seeded_row("b.txt");
    ann_sets(&dav, &b_txt, "trashed_at", Value::from(500));
    ann_sets(&dav, &seeded.shared_folder, "trashed_at", Value::from(7000));
    let others = [seeded_row("a.txt"), seeded_row("c.pdf")];
    marks_when(&dav, |marks| others.iter().all(|id| marks.get(id) == Some(&Value::from(7000))));
    let (ann, bob) = (dav.client(ANN), dav.client(BOB));
    let ann_shared = format!("{}/Shared", docs(&dav));
    let bob_shared = format!("/dav/files/{}/drive/Shared", seeded.bob);
    for (client, base) in [(&ann, &ann_shared), (&bob, &bob_shared)] {
        for name in ["", "/a.txt", "/b.txt", "/c.pdf"] {
            assert_eq!(propfind(client, &format!("{base}{name}")).status, 404, "{base}{name}");
        }
    }
    ann_sets(&dav, &seeded.shared_folder, "trashed_at", Value::Null);
    marks_when(&dav, |marks| others.iter().all(|id| marks.get(id) == Some(&Value::Null)));
    for (client, base) in [(&ann, &ann_shared), (&bob, &bob_shared)] {
        for name in ["", "/a.txt", "/c.pdf"] {
            assert_eq!(propfind(client, &format!("{base}{name}")).status, 207, "{base}{name}");
        }
        assert_eq!(propfind(client, &format!("{base}/b.txt")).status, 404, "{base}/b.txt keeps its own mark");
    }
}

/// F8 (RFC 4918 section 9.3, RFC 5689): a new folder is 201; the same again is 405; under a missing parent it is 409; a
/// body that is not an extended MKCOL is 415; an extended MKCOL of a calendar below `/dav/files/` is 403. The twin: an
/// extended MKCOL of a plain collection is 201.
#[test]
fn mkcol_rules() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let folder = format!("{}/New/", docs(&dav));
    let answer = client.send("MKCOL", &folder, &[], b"");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let answer = propfind(&client, &folder);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(answer.xml().contains("<D:collection/>"), "{}", shown(&answer));
    assert_eq!(client.send("MKCOL", &folder, &[], b"").status, 405);
    assert_eq!(client.send("MKCOL", &format!("{}/Nope/x/", docs(&dav)), &[], b"").status, 409);
    let answer = client.send("MKCOL", &format!("{}/Body/", docs(&dav)), &[("Content-Type", "text/plain")], b"hello");
    assert_eq!(answer.status, 415, "{}", shown(&answer));
    // Fix round 1, M4: a body over `maxXmlBytes` (1 MiB by default) is 413.
    let large = vec![b' '; 1024 * 1024 + 1];
    let answer = client.send("MKCOL", &format!("{}/Large/", docs(&dav)), &[("Content-Type", "application/xml")], &large);
    assert_eq!(answer.status, 413, "{}", shown(&answer));
    let extended = |kind: &str| {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?><D:mkcol xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:resourcetype><D:collection/>{kind}</D:resourcetype></D:prop></D:set></D:mkcol>"#
        )
    };
    let answer =
        client.send("MKCOL", &format!("{}/Cal/", docs(&dav)), &[("Content-Type", "application/xml")], extended("<C:calendar/>").as_bytes());
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    let answer = client.send("MKCOL", &format!("{}/Plain/", docs(&dav)), &[("Content-Type", "application/xml")], extended("").as_bytes());
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_name(&dav, &dav.seeded.ann);
    assert_eq!(rows["New"]["is_folder"], true);
    assert!(!rows.contains_key("Nope") && !rows.contains_key("x") && !rows.contains_key("Body") && !rows.contains_key("Cal"));
}

/// F9 (plan ruling 16): one range gives 206 with `Content-Range`; more than one range, or a range that does not parse,
/// gives 200 with the whole body; a range past the end gives 416.
#[test]
fn ranges() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let path = format!("{}/r.txt", docs(&dav));
    assert_eq!(put(&client, &path, &[], b"abcde").status, 201);
    for (range, body, content_range) in [
        ("bytes=0-1", &b"ab"[..], "bytes 0-1/5"),
        ("bytes=-2", b"de", "bytes 3-4/5"),
        ("bytes=2-", b"cde", "bytes 2-4/5"),
        ("bytes=3-9", b"de", "bytes 3-4/5"),
    ] {
        let answer = get(&client, &path, &[("Range", range)]);
        assert_eq!(answer.status, 206, "{range}");
        assert_eq!(answer.body, body, "{range}");
        assert_eq!(answer.header("Content-Range"), Some(content_range), "{range}");
        assert_eq!(answer.header("Content-Length"), Some(body.len().to_string().as_str()), "{range}");
    }
    for range in ["bytes=0-1,3-4", "bytes=x", "lines=0-1"] {
        let answer = get(&client, &path, &[("Range", range)]);
        assert_eq!(answer.status, 200, "{range}");
        assert_eq!(answer.body, b"abcde", "{range}");
    }
    let answer = get(&client, &path, &[("Range", "bytes=9-")]);
    assert_eq!(answer.status, 416);
    assert_eq!(answer.header("Content-Range"), Some("bytes */5"));
}

/// F10 (plan ruling 15): two rows `x.txt` in one folder (the second made through sync): Depth 1 lists `x.txt` and
/// `x (<6 chars>).txt`; a GET of the shown name gives the second row's bytes; a PUT and a MKCOL to the shown name are 409.
#[test]
fn duplicate_names_are_shown_apart() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let folder = docs(&dav);
    assert_eq!(put(&client, &format!("{folder}/x.txt"), &[], b"one").status, 201);
    assert_eq!(put(&client, &format!("{folder}/y.txt"), &[], b"two").status, 201);
    let rows = rows_by_name(&dav, &dav.seeded.ann);
    let (x_id, y_id) = (rows["x.txt"]["id"].as_str().unwrap().to_string(), rows["y.txt"]["id"].as_str().unwrap().to_string());
    ann_sets(&dav, &y_id, "name", Value::from("x.txt"));
    let (first, second, second_bytes) = if x_id < y_id { (&x_id, &y_id, &b"two"[..]) } else { (&y_id, &x_id, &b"one"[..]) };
    let first_bytes: &[u8] = if second_bytes == b"two" { b"one" } else { b"two" };
    assert_ne!(first, second);
    let tail = &second[second.len() - 6..];
    let shown_name = format!("x%20({tail}).txt");
    let answer = client.send("PROPFIND", &format!("{folder}/"), &[("Depth", "1")], b"");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    assert!(xml.contains("/Documents/x.txt</D:href>") && xml.contains(&format!("/Documents/{shown_name}</D:href>")), "{xml}");
    assert_eq!(get(&client, &format!("{folder}/x.txt"), &[]).body, first_bytes);
    assert_eq!(get(&client, &format!("{folder}/{shown_name}"), &[]).body, second_bytes);
    let answer = put(&client, &format!("{folder}/{shown_name}"), &[], b"three");
    assert_eq!(answer.status, 409, "{}", shown(&answer));
    assert!(answer.xml().contains("dav_name_shown"), "{}", shown(&answer));
    assert_eq!(client.send("MKCOL", &format!("{folder}/{shown_name}/"), &[], b"").status, 409);
    assert_eq!(get(&client, &format!("{folder}/{shown_name}"), &[]).body, second_bytes, "the refused PUT writes nothing");
}

/// The start of the `update` hook of the example, which fix round 1 (I1) extends in a copy: the hook refuses the mark of
/// `locked.txt` (a rule of the app), and the mark of `killer.txt` deletes `victim.txt` in its transaction (a row that is
/// gone when the walk writes it).
const UPDATE_HOOK: &str = "hooks.before('drive/items', 'update', async ({ record, old, db }) => {\n    record.updated = Date.now()";

/// The lines that fix round 1 adds at the start of [`UPDATE_HOOK`].
const UPDATE_HOOK_ADDED: &str = "\n    const trashed = old.trashed_at == null && record.trashed_at != null\n\
    if (trashed && record.name === 'locked.txt') throw reject('locked', 'this row stays')\n\
    if (trashed && record.name === 'killer.txt') {\n\
        for (const victim of await db.find('drive/items', { where: eq(item.name, 'victim.txt') })) await db.delete('drive/items', victim.id)\n\
    }";

/// Fix round 1, I1 (the coordinator ruling): a walk below a deleted folder goes on past a row that the app refuses and
/// past a row that is gone. A folder holds 8 rows: `locked.txt` (the app's hook refuses its mark), `killer.txt` (its
/// mark deletes `victim.txt`, which comes after it in id order, so the walk finds it gone), and 5 other files. Each other
/// row gets the folder's mark; `locked.txt` stays unmarked; the log has one `dav_walk_row_failed` line for it (with its
/// id and the code, and no value of the row) and one `dav_walk_done` line with `failed` 1.
#[test]
fn a_refused_and_a_gone_row_do_not_stop_the_walk() {
    let (dav, log) = DavApp::start_logged(|app| {
        without_the_drive_job(app);
        replace_in(app, "packages/drive/server/index.ts", UPDATE_HOOK, &format!("{UPDATE_HOOK}{UPDATE_HOOK_ADDED}"));
    });
    let ann = dav.seeded.ann.clone();
    let folder = test_id("walk-f");
    let pair = [test_id("walk-k1"), test_id("walk-k2")];
    let (killer, victim) = if pair[0] < pair[1] { (pair[0].clone(), pair[1].clone()) } else { (pair[1].clone(), pair[0].clone()) };
    let row = |id: &str, name: &str| json!({ "id": id, "name": name, "is_folder": false, "owner": ann, "parent": folder });
    let mut rows = vec![json!({ "id": folder, "name": "walk-f", "is_folder": true, "owner": ann, "parent": null })];
    rows.extend([row(&test_id("walk-l"), "locked.txt"), row(&killer, "killer.txt"), row(&victim, "victim.txt")]);
    let others: Vec<String> = (0..5).map(|index| test_id(&format!("walk-o{index}"))).collect();
    rows.extend(others.iter().enumerate().map(|(index, id)| row(id, &format!("other-{index}.txt"))));
    insert_rows(&dav, &ann, rows);

    let answer = dav.client(ANN).send("DELETE", &format!("/dav/files/{ann}/drive/walk-f/"), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let marked: Vec<String> = others.iter().cloned().chain([killer.clone()]).collect();
    let marks = marks_when(&dav, |marks| {
        let mark = marks.get(&folder);
        mark.is_some_and(Value::is_i64) && marked.iter().all(|id| marks.get(id) == mark) && !marks.contains_key(&victim)
    });
    assert_eq!(marks[&test_id("walk-l")], Value::Null, "the refused row stays unmarked");

    // The walk ends after its last mark: a stop between the two would leave its end to the next start.
    let mut lines = log.until("dav_walk_done");
    lines.extend(log.stop(dav));
    let failed: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_walk_row_failed").collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["fields"]["row"], Value::from(test_id("walk-l")), "{}", failed[0]);
    assert_eq!(failed[0]["fields"]["code"], "locked", "{}", failed[0]);
    assert!(!failed[0].to_string().contains("locked.txt"), "no value of the row: {}", failed[0]);
    let faults: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_walk_fault").collect();
    assert!(faults.is_empty(), "a refused or a gone row is no fault of the server: {faults:?}");
    let done: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_walk_done").collect();
    assert_eq!(done.len(), 1, "the walk ends: {done:?}");
    assert_eq!(done[0]["fields"]["failed"], 1, "{}", done[0]);
}

/// A `PROPPATCH` that sets the dead property `X:color` of `path` to `value`; it must pass.
fn set_color(client: &DavClient, path: &str, value: &str) {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate xmlns:D="DAV:" xmlns:X="urn:x"><D:set><D:prop><X:color>{value}</X:color></D:prop></D:set></D:propertyupdate>"#
    );
    let answer = client.send("PROPPATCH", path, &[("Content-Type", "application/xml")], body.as_bytes());
    assert!(answer.status == 207 && answer.xml().contains("HTTP/1.1 200"), "{}", shown(&answer));
}

/// True when `path` has the dead property `X:color` for `client`.
fn has_color(client: &DavClient, path: &str) -> bool {
    let body =
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><X:color xmlns:X="urn:x"/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", path, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    answer.xml().contains("<color xmlns=\"urn:x\">")
}

/// Fix round 1, M2 (the coordinator ruling: the `_dav_props` rows of each marked row go): on a copy with no `drive-mark`
/// job, Ann's dead properties on `c.pdf`, on `Shared` and on `a.txt` (below it) are gone after her DELETE of `c.pdf` and
/// of `Shared/` (the request and the walk), when the rows come back through the web app. The twin: a property that Ann
/// sets on `b.txt` after it comes back stays.
#[test]
fn a_delete_removes_the_dead_properties() {
    let dav = DavApp::start_edited(without_the_drive_job, &[]);
    let seeded = &dav.seeded;
    let client = dav.client(ANN);
    let shared = format!("{}/Shared", docs(&dav));
    for path in [format!("{shared}/c.pdf"), format!("{shared}/"), format!("{shared}/a.txt"), format!("{shared}/b.txt")] {
        set_color(&client, &path, "red");
    }
    assert_eq!(client.send("DELETE", &format!("{shared}/c.pdf"), &[], b"").status, 204);
    assert_eq!(client.send("DELETE", &format!("{shared}/"), &[], b"").status, 204);
    let (a_txt, b_txt, c_pdf) = (seeded_row("a.txt"), seeded_row("b.txt"), seeded_row("c.pdf"));
    marks_when(&dav, |marks| marks.get(&a_txt).is_some_and(Value::is_i64) && marks.get(&b_txt).is_some_and(Value::is_i64));
    for id in [&seeded.shared_folder, &a_txt, &c_pdf, &b_txt] {
        ann_sets(&dav, id, "trashed_at", Value::Null);
    }
    assert!(!has_color(&client, &format!("{shared}/c.pdf")), "the DELETE of a file removes its properties");
    assert!(!has_color(&client, &format!("{shared}/")), "the DELETE of a folder removes its properties");
    assert!(!has_color(&client, &format!("{shared}/a.txt")), "the walk removes the properties of a row below");
    set_color(&client, &format!("{shared}/b.txt"), "blue");
    assert!(has_color(&client, &format!("{shared}/b.txt")), "a property set after the walk stays");
}

/// Fix round 1, M3: a row below a deleted folder that the deleting user cannot read stays as it is, and the log counts it
/// (one `dav_walk_rows_hidden` line with `count` 1 and no id of the row). Bob, a writer of `Shared`, puts `bobs.txt` there:
/// Ann cannot read it (it is Bob's, and no share names her). Ann deletes `Documents/`; the rows that she reads get the
/// mark, and `bobs.txt` does not.
#[test]
fn rows_that_the_user_cannot_read_are_counted() {
    let (dav, log) = DavApp::start_logged(without_the_drive_job);
    let seeded = &dav.seeded;
    let set = json!({ "role": "writer" });
    let ops = json!([{ "op": "update", "collection": "drive/shares", "id": seeded_row("shared-bob"), "set": set }]);
    let answer = dav.sync_write(&seeded.ann, ops);
    assert!(answer["error"].is_null(), "{answer}");
    let answer = put(&dav.client(BOB), &format!("/dav/files/{}/drive/Shared/bobs.txt", seeded.bob), &[], b"bob");
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let bobs = rows_by_name(&dav, &seeded.bob)["bobs.txt"]["id"].as_str().unwrap().to_string();
    assert!(!rows_by_name(&dav, &seeded.ann).contains_key("bobs.txt"), "Ann cannot read bobs.txt");

    let answer = dav.client(ANN).send("DELETE", &format!("{}/", docs(&dav)), &[], b"");
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let below = [seeded.shared_folder.clone(), seeded_row("a.txt"), seeded_row("b.txt"), seeded_row("c.pdf")];
    marks_when(&dav, |marks| below.iter().all(|id| marks.get(id).is_some_and(Value::is_i64)));
    let bob_rows = rows_by_name(&dav, &seeded.bob);
    assert_eq!(bob_rows["bobs.txt"]["trashed_at"], Value::Null, "the hidden row stays as it is");

    let lines = log.stop(dav);
    let hidden: Vec<&Value> = lines.iter().filter(|line| line["fields"]["event"] == "dav_walk_rows_hidden").collect();
    assert_eq!(hidden.len(), 1, "{hidden:?}");
    assert_eq!(hidden[0]["fields"]["count"], 1, "{}", hidden[0]);
    assert!(!hidden[0].to_string().contains(&bobs), "no id of the hidden row: {}", hidden[0]);
}

/// A `dav.hooks` entry of `drive` for fix round 1, M6: at a PUT of the existing `swap.txt` whose file is not of 7 bytes,
/// the hook stores the text `swapped` and puts it in the row: the row changes between the resolve and the write.
const SWAP_HOOK: &str = "\nregistries.provide('dav.hooks', async (input, ctx) => {\n\
    const name = input.set ? input.set.name : undefined\n\
    if (name === 'swap.txt' && input.create === false && typeof input.resource === 'string') {\n\
        const row = await ctx.db.get('drive/items', input.resource)\n\
        if (row !== null && row.file != null) {\n\
            const stored = await files.get(row.file)\n\
            await stored.body.cancel()\n\
            if (stored.file.size !== 7) {\n\
                const swapped = await files.put('swapped', { name: 'swap.txt', type: 'text/plain' })\n\
                await ctx.db.update('drive/items', input.resource, { file: swapped.id })\n\
            }\n\
        }\n\
    }\n\
    return { ok: true }\n\
})\n";

/// Fix round 1, M6: the retry of a stale PUT judges `If-None-Match` again on the row as it is then. The hook changes the
/// file of `swap.txt` to `swapped` between the resolve and the write; a PUT with `If-None-Match` of the tag of `swapped`
/// passes the first check, and its retry is 412, with nothing written. The twin: the same PUT with no condition is 204.
#[test]
fn a_stale_put_checks_if_none_match_again() {
    let dav = DavApp::start_edited(
        |app| {
            let path = app.join("packages/drive/server/index.ts");
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, text + SWAP_HOOK).unwrap();
        },
        &[],
    );
    let client = dav.client(ANN);
    let path = format!("{}/swap.txt", docs(&dav));
    assert_eq!(put(&client, &path, &[], b"orig").status, 201);
    let swapped = etag_of(b"swapped");
    let answer = put(&client, &path, &[("If-None-Match", &swapped)], b"final");
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    assert_eq!(get(&client, &path, &[]).body, b"swapped", "the refused PUT writes nothing");
    assert_eq!(put(&client, &path, &[], b"final").status, 204);
    assert_eq!(get(&client, &path, &[]).body, b"final");
}
