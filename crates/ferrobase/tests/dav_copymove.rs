//! COPY with shared blobs and MOVE of files and folders (plan dav-2, Task 9, C1-C7; DAV spec sections 13.2, 13.3 and
//! ruling 18; the coordinator correction of Task 9: a COPY of a large folder is never refused for its size).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer, a frame of a sync socket or the
//! end of a process. No password and no `Authorization` header goes into a failure message: each assert names a status,
//! a header of the answer or a body of the answer.
#![cfg(unix)]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[allow(dead_code, reason = "the harness of all the DAV tests; this file uses a part of it")]
mod dav_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use dav_support::{DavAnswer, DavApp, DavClient};
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const CARL: &str = "carl@example.test";

/// The environment variable of the test seam of the binary that ends each tree COPY after this count of committed steps,
/// as a stop of the server in the middle of the COPY does.
const COPY_STEPS: &str = "FERROBASE_TEST_DAV_COPY_STEPS";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The path of Ann's `Documents` folder (no end slash).
fn docs(dav: &DavApp) -> String {
    format!("/dav/files/{}/drive/Documents", dav.seeded.ann)
}

/// A `COPY` or a `MOVE` of `path` to `destination` with the extra headers `headers`.
fn send_to(client: &DavClient, method: &str, path: &str, destination: &str, headers: &[(&str, &str)]) -> DavAnswer {
    let mut all = vec![("Destination", destination)];
    all.extend_from_slice(headers);
    client.send(method, path, &all, b"")
}

/// A `PROPFIND` of `path` with `Depth: 0`.
fn propfind(client: &DavClient, path: &str) -> DavAnswer {
    client.send("PROPFIND", path, &[("Depth", "0")], b"")
}

/// A `GET` of `path`.
fn get(client: &DavClient, path: &str) -> DavAnswer {
    client.send("GET", path, &[], b"")
}

/// The rows of `drive/items` that `user_id` reads, by id.
fn rows_by_id(dav: &DavApp, user_id: &str) -> BTreeMap<String, Value> {
    dav.sync_rows(user_id, "drive/items").into_iter().map(|row| (row["id"].as_str().unwrap_or_default().to_string(), row)).collect()
}

/// The rows of `drive/items` that `user_id` reads, by name (a name of two rows gives the last of them).
fn rows_by_name(dav: &DavApp, user_id: &str) -> BTreeMap<String, Value> {
    dav.sync_rows(user_id, "drive/items").into_iter().map(|row| (row["name"].as_str().unwrap_or_default().to_string(), row)).collect()
}

/// The ids of `root` and of each row below it in `rows`.
fn tree_of(rows: &BTreeMap<String, Value>, root: &str) -> BTreeSet<String> {
    let mut tree = BTreeSet::from([root.to_string()]);
    loop {
        let more: Vec<String> = rows
            .values()
            .filter(|row| row["parent"].as_str().is_some_and(|parent| tree.contains(parent)))
            .filter_map(|row| row["id"].as_str().map(str::to_string))
            .filter(|id| !tree.contains(id))
            .collect();
        if more.is_empty() {
            return tree;
        }
        tree.extend(more);
    }
}

/// The names of the rows `ids` of `rows`, sorted (a name of many rows is there many times).
fn names_of(rows: &BTreeMap<String, Value>, ids: &BTreeSet<String>) -> Vec<String> {
    let mut names: Vec<String> = ids.iter().map(|id| rows[id]["name"].as_str().unwrap_or_default().to_string()).collect();
    names.sort();
    names
}

/// The seed id of `key` of the drive seed.
fn seeded_row(key: &str) -> String {
    ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, key).unwrap()
}

/// Inserts `rows` into `drive/items` as `user_id`, 50 rows in each write; each write must pass.
fn insert_rows(dav: &DavApp, user_id: &str, rows: Vec<Value>) {
    for chunk in rows.chunks(50) {
        let ops: Vec<Value> = chunk.iter().map(|row| json!({ "op": "insert", "collection": "drive/items", "row": row })).collect();
        let answer = dav.sync_write(user_id, Value::from(ops));
        assert!(answer["error"].is_null(), "an insert failed: {answer}");
    }
}

/// A row of `drive/items` of `owner` with the test id of `key`, below `parent` (none for a root row).
fn row_of(owner: &str, key: &str, parent: Option<&str>, folder: bool) -> Value {
    json!({ "id": test_id(key), "name": key, "is_folder": folder, "owner": owner, "parent": parent })
}

/// The 250 rows of the folder `big` of Ann: `big`, `big/big-sub`, 130 files in `big` and 118 in `big-sub` (more than
/// one step of a tree COPY in each folder). Gives the id of `big`.
fn insert_big_tree(dav: &DavApp) -> String {
    let ann = dav.seeded.ann.clone();
    let root = test_id("big");
    let middle = test_id("big-sub");
    let mut rows = vec![row_of(&ann, "big", None, true), row_of(&ann, "big-sub", Some(&root), true)];
    rows.extend((0..130).map(|index| row_of(&ann, &format!("b-{index}"), Some(&root), false)));
    rows.extend((0..118).map(|index| row_of(&ann, &format!("bs-{index}"), Some(&middle), false)));
    assert_eq!(rows.len(), 250);
    insert_rows(dav, &ann, rows);
    root
}

/// A `PROPPATCH` that sets the dead property `X:color` of `path` to `value`; it must pass.
fn set_color(client: &DavClient, path: &str, value: &str) {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate xmlns:D="DAV:" xmlns:X="urn:x"><D:set><D:prop><X:color>{value}</X:color></D:prop></D:set></D:propertyupdate>"#
    );
    let answer = client.send("PROPPATCH", path, &[("Content-Type", "application/xml")], body.as_bytes());
    assert!(answer.status == 207 && answer.xml().contains("HTTP/1.1 200"), "{}", shown(&answer));
}

/// The value of the dead property `X:color` of `path` for `client`; `None` when the resource has none.
fn color_of(client: &DavClient, path: &str) -> Option<String> {
    let body =
        r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><X:color xmlns:X="urn:x"/></D:prop></D:propfind>"#;
    let answer = client.send("PROPFIND", path, &[("Depth", "0"), ("Content-Type", "application/xml")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let value = xml.split("<color xmlns=\"urn:x\">").nth(1)?.split("</color>").next()?;
    Some(value.to_string())
}

/// `text` of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// C1 (spec 13.2): Ann's COPY of `Shared/a.txt` to `Documents/a2.txt` (an absolute URL of the same host) is 201. Both
/// paths give the same bytes and the same ETag (the hash of the blob); the two rows name two `_files` rows (the blob is
/// shared, the file rows are not). The new row is Ann's, in `Documents`.
#[test]
fn copy_a_file_shares_the_blob() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let source = format!("{}/Shared/a.txt", docs(&dav));
    let target = format!("{}/a2.txt", docs(&dav));
    let answer = send_to(&client, "COPY", &source, &format!("{}{target}", dav.server.url), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let (first, second) = (get(&client, &source), get(&client, &target));
    assert_eq!(second.status, 200, "{}", shown(&second));
    assert_eq!(first.body, second.body);
    assert!(first.header("ETag").is_some() && first.header("ETag") == second.header("ETag"), "{:?} {:?}", first.headers, second.headers);
    let rows = rows_by_name(&dav, &dav.seeded.ann);
    let (old, new) = (&rows["a.txt"], &rows["a2.txt"]);
    assert_ne!(old["id"], new["id"]);
    assert!(new["file"].is_string() && old["file"].is_string() && new["file"] != old["file"], "two file rows: {old} {new}");
    assert_eq!(new["owner"], Value::from(dav.seeded.ann.as_str()), "{new}");
    assert_eq!(new["parent"], Value::from(dav.seeded.ann_root.as_str()), "{new}");
}

/// C2 (spec 13.2, 13.5): Ann's COPY of `Shared/` (3 files) to `Documents/Copy/` (a path Destination) is 201 with 4 new
/// rows, each visible, with the bytes of the files; her dead property on `a.txt` is copied to `Copy/a.txt`. A COPY with
/// `Depth: 0` makes the folder only. Her MOVE of `Documents/Copy/` to `Documents/Moved/` is 201: the ids of the 4 rows
/// stay, `Copy/` is 404, and the dead property stays on the row (the resource key does not change).
#[test]
fn copy_and_move_a_tree() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    let client = dav.client(ANN);
    set_color(&client, &format!("{}/Shared/a.txt", docs(&dav)), "red");
    let answer = send_to(&client, "COPY", &format!("{}/Shared/", docs(&dav)), &format!("{}/Copy/", docs(&dav)), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let copy = rows.values().find(|row| row["name"] == "Copy").unwrap_or_else(|| panic!("no Copy row: {rows:?}"));
    let copy_id = copy["id"].as_str().unwrap().to_string();
    let tree = tree_of(&rows, &copy_id);
    assert_eq!(names_of(&rows, &tree), ["Copy", "a.txt", "b.txt", "c.pdf"], "{rows:?}");
    assert!(tree.iter().all(|id| rows[id]["trashed_at"].is_null()), "each copied row is visible: {rows:?}");
    for name in ["a.txt", "b.txt", "c.pdf"] {
        let (old, new) = (get(&client, &format!("{}/Shared/{name}", docs(&dav))), get(&client, &format!("{}/Copy/{name}", docs(&dav))));
        assert_eq!(new.status, 200, "{name}: {}", shown(&new));
        assert_eq!(old.body, new.body, "{name}");
    }
    assert_eq!(color_of(&client, &format!("{}/Copy/a.txt", docs(&dav))).as_deref(), Some("red"), "the COPY copies the dead property");

    let answer = send_to(&client, "COPY", &format!("{}/Shared/", docs(&dav)), &format!("{}/Empty/", docs(&dav)), &[("Depth", "0")]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let empty = rows.values().find(|row| row["name"] == "Empty").unwrap_or_else(|| panic!("no Empty row: {rows:?}"));
    assert_eq!(tree_of(&rows, empty["id"].as_str().unwrap()).len(), 1, "Depth 0 copies the folder only");

    let answer = send_to(&client, "MOVE", &format!("{}/Copy/", docs(&dav)), &format!("{}/Moved/", docs(&dav)), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let moved = rows_by_id(&dav, &ann);
    assert_eq!(moved[&copy_id]["name"], "Moved", "the MOVE keeps the id of the folder");
    assert_eq!(tree_of(&moved, &copy_id), tree, "the MOVE keeps the ids of the rows below");
    assert_eq!(propfind(&client, &format!("{}/Copy/", docs(&dav))).status, 404);
    assert_eq!(propfind(&client, &format!("{}/Moved/a.txt", docs(&dav))).status, 207);
    assert_eq!(color_of(&client, &format!("{}/Moved/a.txt", docs(&dav))).as_deref(), Some("red"), "the MOVE keeps the property");
}

/// C3 (RFC 4918 sections 9.8 and 9.9; spec 13.3): a COPY onto a name that exists with `Overwrite: F` is 412 and writes
/// nothing; with `Overwrite: T` it is 204, the target has the new bytes and the old target row is in the trash. A MOVE
/// with `Overwrite: T` onto a folder puts the folder and the row below it in the trash with one mark. The refusals: the
/// same source and target is 403; a target below the source is 403; a missing target parent is 409; a bad `Overwrite`
/// is 400; a MOVE with `Overwrite: F` onto a name that exists is 412.
#[test]
fn overwrite_rules() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    let client = dav.client(ANN);
    let a_txt = format!("{}/Shared/a.txt", docs(&dav));
    let target = format!("{}/t.txt", docs(&dav));
    assert_eq!(client.send("PUT", &target, &[], b"old").status, 201);
    let old_id = rows_by_name(&dav, &ann)["t.txt"]["id"].as_str().unwrap().to_string();
    let answer = send_to(&client, "COPY", &a_txt, &target, &[("Overwrite", "F")]);
    assert_eq!(answer.status, 412, "{}", shown(&answer));
    assert_eq!(get(&client, &target).body, b"old", "a refused COPY writes nothing");
    let answer = send_to(&client, "COPY", &a_txt, &target, &[("Overwrite", "T")]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    assert_eq!(get(&client, &target).body, get(&client, &a_txt).body);
    let rows = rows_by_id(&dav, &ann);
    assert!(rows[&old_id]["trashed_at"].is_i64(), "the old target is in the trash: {}", rows[&old_id]);

    for (method, source, destination, headers, status) in [
        ("COPY", a_txt.clone(), a_txt.clone(), vec![], 403),
        ("MOVE", a_txt.clone(), a_txt.clone(), vec![], 403),
        ("COPY", format!("{}/Shared/", docs(&dav)), format!("{}/Shared/In/", docs(&dav)), vec![], 403),
        ("MOVE", format!("{}/Shared/", docs(&dav)), format!("{}/Shared/In/", docs(&dav)), vec![], 403),
        ("COPY", a_txt.clone(), format!("{}/Nope/x.txt", docs(&dav)), vec![], 409),
        ("MOVE", a_txt.clone(), format!("{}/Nope/x.txt", docs(&dav)), vec![], 409),
        ("COPY", a_txt.clone(), format!("{}/u.txt", docs(&dav)), vec![("Overwrite", "maybe")], 400),
        ("MOVE", a_txt.clone(), target.clone(), vec![("Overwrite", "F")], 412),
    ] {
        let answer = send_to(&client, method, &source, &destination, &headers);
        assert_eq!(answer.status, status, "{method} {source} -> {destination}: {}", shown(&answer));
    }
    assert_eq!(get(&client, &a_txt).status, 200, "the refused MOVEs keep the source");

    assert_eq!(client.send("MKCOL", &format!("{}/Tgt/", docs(&dav)), &[], b"").status, 201);
    assert_eq!(client.send("PUT", &format!("{}/Tgt/in.txt", docs(&dav)), &[], b"in").status, 201);
    let before = rows_by_name(&dav, &ann);
    let (tgt, inner) = (before["Tgt"]["id"].as_str().unwrap().to_string(), before["in.txt"]["id"].as_str().unwrap().to_string());
    let answer = send_to(&client, "MOVE", &target, &format!("{}/Tgt", docs(&dav)), &[]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let answer = propfind(&client, &format!("{}/Tgt", docs(&dav)));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(!answer.xml().contains("<D:collection/>"), "the target is the moved file now: {}", shown(&answer));
    let marks = dav.sync_rows_until(&ann, "drive/items", |rows| rows.get(&inner).is_some_and(|row| row["trashed_at"].is_i64()));
    assert!(marks[&tgt]["trashed_at"].is_i64(), "{}", marks[&tgt]);
    assert_eq!(marks[&tgt]["trashed_at"], marks[&inner]["trashed_at"], "one mark for the old folder and the row below it");
}

/// C4 (RFC 4918 section 9.8.5; spec 13.2): a `Destination` on another host is 502; one below `/dav/cal/` is 502
/// `dav_cross_entry`, and so is one outside the DAV tree. A `Destination` with a `..` segment, an empty segment or an
/// encoded NUL is 400; a `Destination` of another user's tree is 403; no `Destination` is 400. Nothing is written.
#[test]
fn cross_entry_and_cross_host() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let a_txt = format!("{}/Shared/a.txt", docs(&dav));
    let ann = &dav.seeded.ann;
    for method in ["COPY", "MOVE"] {
        let answer = send_to(&client, method, &a_txt, &format!("http://elsewhere.example{}/z.txt", docs(&dav)), &[]);
        assert_eq!(answer.status, 502, "{method}: {}", shown(&answer));
        for destination in [format!("/dav/cal/{ann}/x/y/z.ics"), "/api/z.txt".to_string()] {
            let answer = send_to(&client, method, &a_txt, &destination, &[]);
            assert_eq!(answer.status, 502, "{method} {destination}: {}", shown(&answer));
            assert!(answer.xml().contains("<F:code>dav_cross_entry</F:code>"), "{method} {destination}: {}", shown(&answer));
        }
        for destination in [
            format!("{}/Shared/../z.txt", docs(&dav)),
            format!("{}/Shared/%2e%2e/z.txt", docs(&dav)),
            format!("{}//z.txt", docs(&dav)),
            format!("{}/z%00.txt", docs(&dav)),
        ] {
            let answer = send_to(&client, method, &a_txt, &destination, &[]);
            assert_eq!(answer.status, 400, "{method} {destination}: {}", shown(&answer));
        }
        let answer = send_to(&client, method, &a_txt, &format!("/dav/files/{}/drive/Bob%20files/z.txt", dav.seeded.bob), &[]);
        assert_eq!(answer.status, 403, "{method}: {}", shown(&answer));
        let answer = client.send(method, &a_txt, &[], b"");
        assert_eq!(answer.status, 400, "{method} with no Destination: {}", shown(&answer));
    }
    let rows = rows_by_name(&dav, ann);
    assert!(!rows.contains_key("z.txt") && !rows.contains_key("z\0.txt"), "nothing is written: {rows:?}");
    assert_eq!(get(&client, &a_txt).status, 200);
}

/// C5 (spec 12, 20.1) [Security]: Bob, a reader of `Shared`, cannot MOVE `Shared/a.txt` out to `Bob files/` (403
/// `need-privileges`), nor MOVE his share root `Shared` into `Bob files/` (403); the rows stay as they are. His COPY of
/// `a.txt` to `Bob files/` is 201: he reads it and creates in his own folder, and the copy is his. His COPY into `Shared/`
/// is 403. A COPY reads as the user: Bob's COPY of `Shared/` holds the rows that he reads and not `Deep/deep.txt` (two
/// levels below the share). Carl, who reads nothing, is 404 on Ann's path.
#[test]
fn a_reader_cannot_move_out() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let bob = dav.client(BOB);
    let bob_shared = format!("/dav/files/{}/drive/Shared", seeded.bob);
    let bob_files = format!("/dav/files/{}/drive/Bob%20files", seeded.bob);
    for (source, destination) in
        [(format!("{bob_shared}/a.txt"), format!("{bob_files}/a.txt")), (format!("{bob_shared}/"), format!("{bob_files}/Shared/"))]
    {
        let answer = send_to(&bob, "MOVE", &source, &destination, &[]);
        assert_eq!(answer.status, 403, "{source}: {}", shown(&answer));
        assert!(answer.xml().contains("<D:need-privileges/>"), "{}", shown(&answer));
    }
    let rows = rows_by_id(&dav, &seeded.ann);
    assert_eq!(rows[&seeded.file_a]["parent"], Value::from(seeded.shared_folder.as_str()), "a.txt stays in Shared");
    assert_eq!(rows[&seeded.shared_folder]["parent"], Value::from(seeded.ann_root.as_str()), "Shared stays in Documents");

    let answer = send_to(&bob, "COPY", &format!("{bob_shared}/a.txt"), &format!("{bob_files}/a.txt"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let copied = get(&bob, &format!("{bob_files}/a.txt"));
    assert_eq!(copied.status, 200);
    assert_eq!(copied.header("ETag"), get(&bob, &format!("{bob_shared}/a.txt")).header("ETag"));
    let bob_rows = rows_by_id(&dav, &seeded.bob);
    let copy = bob_rows.iter().find(|(id, row)| row["name"] == "a.txt" && **id != seeded.file_a).map(|(_, row)| row).unwrap();
    assert_eq!(copy["owner"], Value::from(seeded.bob.as_str()), "the copy is Bob's: {copy}");
    assert_eq!(copy["parent"], Value::from(seeded_row("bob-files").as_str()), "{copy}");

    let answer = send_to(&bob, "COPY", &format!("{bob_shared}/a.txt"), &format!("{bob_shared}/a3.txt"), &[]);
    assert_eq!(answer.status, 403, "{}", shown(&answer));
    assert!(answer.xml().contains("<D:need-privileges/>"), "{}", shown(&answer));

    let ann = seeded.ann.clone();
    let deep = test_id("deep");
    insert_rows(&dav, &ann, vec![row_of(&ann, "deep", Some(&seeded.shared_folder), true), row_of(&ann, "deep.txt", Some(&deep), false)]);
    let answer = send_to(&bob, "COPY", &format!("{bob_shared}/"), &format!("{bob_files}/S2/"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let bob_rows = rows_by_id(&dav, &seeded.bob);
    let s2 = bob_rows.values().find(|row| row["name"] == "S2").unwrap_or_else(|| panic!("no S2: {bob_rows:?}"));
    let tree = tree_of(&bob_rows, s2["id"].as_str().unwrap());
    assert_eq!(names_of(&bob_rows, &tree), ["S2", "a.txt", "b.txt", "c.pdf", "deep"], "only the rows that Bob reads");
    assert!(tree.iter().all(|id| bob_rows[id]["owner"] == seeded.bob.as_str()), "each copied row is Bob's");

    let carl = dav.client(CARL);
    let answer = send_to(&carl, "COPY", &format!("{}/Shared/a.txt", docs(&dav)), &format!("/dav/files/{}/drive/c.txt", seeded.carl), &[]);
    assert_eq!(answer.status, 404, "{}", shown(&answer));
}

/// C6 (the coordinator correction of Task 9): a COPY of a folder of 250 rows (more than one step in each of its two
/// folders) is 201, and the copy holds a visible row for each row of the source.
#[test]
fn copy_of_a_large_folder() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    let source = insert_big_tree(&dav);
    let answer =
        send_to(&dav.client(ANN), "COPY", &format!("/dav/files/{ann}/drive/big/"), &format!("/dav/files/{ann}/drive/big-copy/"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let copy = rows.values().find(|row| row["name"] == "big-copy").unwrap_or_else(|| panic!("no big-copy row"));
    let tree = tree_of(&rows, copy["id"].as_str().unwrap());
    assert_eq!(tree.len(), 250);
    assert!(tree.iter().all(|id| rows[id]["trashed_at"].is_null()), "each copied row is visible");
    let mut expected = names_of(&rows, &tree_of(&rows, &source));
    expected.retain(|name| name != "big");
    let mut got = names_of(&rows, &tree);
    got.retain(|name| name != "big-copy");
    assert_eq!(got, expected);
}

/// C6b (the coordinator correction of Task 9): the server stops in the middle of a COPY of 250 rows (the test seam of the
/// binary ends the COPY after 2 steps). No row of the partial copy is visible: the rows that landed have the staging mark
/// in `trashed_at`, and DAV has no `big-copy`. After the next start the staged rows are gone.
#[test]
fn a_restart_in_the_middle_of_a_copy_leaves_no_partial_copy() {
    let dav = DavApp::start_env(|_| {}, &[(COPY_STEPS, "2")]);
    let ann = dav.seeded.ann.clone();
    let source = insert_big_tree(&dav);
    let before: BTreeSet<String> = rows_by_id(&dav, &ann).into_keys().collect();
    let client = dav.client(ANN);
    let target = format!("/dav/files/{ann}/drive/big-copy/");
    let answer = send_to(&client, "COPY", &format!("/dav/files/{ann}/drive/big/"), &target, &[]);
    assert_eq!(answer.status, 503, "a stop in the middle of the COPY: {}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let staged: Vec<&Value> = rows.iter().filter(|(id, _)| !before.contains(*id)).map(|(_, row)| row).collect();
    assert!(!staged.is_empty() && staged.len() < 250, "the COPY is in the middle: {} rows", staged.len());
    assert!(staged.iter().all(|row| row["trashed_at"].is_i64()), "no row of a partial copy is visible: {staged:?}");
    assert_eq!(propfind(&client, &target).status, 404);

    let dav = dav.restart(&[]);
    let rows = dav.sync_rows_until(&ann, "drive/items", |rows| rows.keys().all(|id| before.contains(id)));
    assert_eq!(rows.len(), before.len(), "the staged rows are gone");
    assert_eq!(tree_of(&rows, &source).len(), 250, "the source stays");
    assert_eq!(propfind(&dav.client(ANN), &target).status, 404);
}

/// A copy whose `drive` package starts no `drive-mark` job: the marks of a copy are cleared by `dav` alone.
fn without_the_drive_job(app: &Path) {
    replace_in(
        app,
        "packages/drive/server/index.ts",
        "await jobs.enqueue('drive-mark', { folder: record.id, from, after: null })",
        "void from",
    );
}

/// C6c (the coordinator correction of Task 9): the server stops in the last pass of a COPY of 250 rows (after 9 steps: 7
/// that write the rows, the clear of the copy root and one page below it), on a copy with no `drive-mark` job. The copy
/// root is visible and some rows below it still have the staging mark. The next start ends the pass: each of the 250
/// rows is visible.
#[test]
fn a_restart_in_the_last_pass_ends_the_copy() {
    let dav = DavApp::start_env(without_the_drive_job, &[(COPY_STEPS, "9")]);
    let ann = dav.seeded.ann.clone();
    insert_big_tree(&dav);
    let before: BTreeSet<String> = rows_by_id(&dav, &ann).into_keys().collect();
    let answer =
        send_to(&dav.client(ANN), "COPY", &format!("/dav/files/{ann}/drive/big/"), &format!("/dav/files/{ann}/drive/big-copy/"), &[]);
    assert_eq!(answer.status, 503, "a stop in the last pass: {}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let copied: Vec<&Value> = rows.iter().filter(|(id, _)| !before.contains(*id)).map(|(_, row)| row).collect();
    assert_eq!(copied.len(), 250, "each row landed");
    let staged = copied.iter().filter(|row| row["trashed_at"].is_i64()).count();
    assert!(staged > 0 && staged < 250, "the pass is in the middle: {staged} rows keep the mark");

    let dav = dav.restart(&[]);
    let rows = dav.sync_rows_until(&ann, "drive/items", |rows| {
        rows.iter().filter(|(id, row)| !before.contains(*id) && row["trashed_at"].is_null()).count() == 250
    });
    let copy = rows.values().find(|row| row["name"] == "big-copy").unwrap_or_else(|| panic!("no big-copy row"));
    assert_eq!(tree_of(&rows, copy["id"].as_str().unwrap()).len(), 250);
}

/// A `dav.hooks` entry of `drive` for C7: it refuses the name `refuse.txt` with 507.
const HOOK: &str = "\nregistries.provide('dav.hooks', async (input) => {\n\
    const name = input.set ? input.set.name : undefined\n\
    if (name === 'refuse.txt') return { refuse: { status: 507, reason: 'over quota' } }\n\
    return { ok: true }\n\
})\n";

/// C7 (spec 9.5): the `beforeWrite` hook of the target runs for a COPY and a MOVE: a refusal (507) writes nothing. The
/// twin: another name passes.
#[test]
fn the_hook_of_the_target_runs() {
    let dav = DavApp::start_edited(
        |app| replace_in(app, "packages/drive/server/index.ts", "const PAGE = 100", &format!("const PAGE = 100{HOOK}")),
        &[],
    );
    let client = dav.client(ANN);
    let a_txt = format!("{}/Shared/a.txt", docs(&dav));
    for method in ["COPY", "MOVE"] {
        let answer = send_to(&client, method, &a_txt, &format!("{}/refuse.txt", docs(&dav)), &[]);
        assert_eq!(answer.status, 507, "{method}: {}", shown(&answer));
        assert!(answer.xml().contains("<F:reason>over quota</F:reason>"), "{}", shown(&answer));
    }
    let answer = send_to(&client, "COPY", &format!("{}/Shared/", docs(&dav)), &format!("{}/Shared2/", docs(&dav)), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &dav.seeded.ann);
    assert!(rows.values().all(|row| row["name"] != "refuse.txt"), "{rows:?}");
    assert_eq!(rows[&dav.seeded.file_a]["parent"], Value::from(dav.seeded.shared_folder.as_str()), "the refused MOVE moves nothing");
    assert!(rows.values().any(|row| row["name"] == "Shared2"));
}

/// The staging mark of a COPY that is not done (fix round 1, I1): 1 ms after the epoch.
const STAGING_MARK: i64 = 1;

/// The id of the row named `name` in `rows` whose parent is `parent`.
fn child_named(rows: &BTreeMap<String, Value>, parent: &str, name: &str) -> String {
    let found = rows.values().find(|row| row["name"] == name && row["parent"] == parent);
    found.and_then(|row| row["id"].as_str()).unwrap_or_else(|| panic!("no {name} below {parent}")).to_string()
}

/// Fix round 1, I1 (b): the server stops in the middle of a COPY (2 steps). Each staged row has the staging mark (1 ms
/// after the epoch). Ann's web restore of the copy root (a sync write of `trashed_at: null`) is refused by the app
/// (`dav_copy_in_progress`), and the root stays hidden. A row that Ann adds in `Documents` meanwhile stays after the next
/// start, and the staged rows go.
#[test]
fn a_web_restore_in_the_middle_of_a_copy_is_refused() {
    let dav = DavApp::start_env(|_| {}, &[(COPY_STEPS, "2")]);
    let ann = dav.seeded.ann.clone();
    insert_big_tree(&dav);
    let before: BTreeSet<String> = rows_by_id(&dav, &ann).into_keys().collect();
    let answer =
        send_to(&dav.client(ANN), "COPY", &format!("/dav/files/{ann}/drive/big/"), &format!("/dav/files/{ann}/drive/big-copy/"), &[]);
    assert_eq!(answer.status, 503, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let staged: Vec<&Value> = rows.iter().filter(|(id, _)| !before.contains(*id)).map(|(_, row)| row).collect();
    assert!(!staged.is_empty() && staged.iter().all(|row| row["trashed_at"] == STAGING_MARK), "{staged:?}");
    let root = rows.values().find(|row| row["name"] == "big-copy").and_then(|row| row["id"].as_str()).unwrap().to_string();
    let ops = json!([{ "op": "update", "collection": "drive/items", "id": root, "set": { "trashed_at": null } }]);
    let answer = dav.sync_write(&ann, ops);
    assert!(answer.to_string().contains("dav_copy_in_progress"), "the restore is refused: {answer}");
    assert_eq!(rows_by_id(&dav, &ann)[&root]["trashed_at"], STAGING_MARK, "the root stays hidden");
    insert_rows(&dav, &ann, vec![row_of(&ann, "mine.txt", Some(&dav.seeded.ann_root), false)]);

    let dav = dav.restart(&[]);
    let rows = dav.sync_rows_until(&ann, "drive/items", |rows| !rows.contains_key(&root));
    assert!(rows.keys().all(|id| before.contains(id) || *id == test_id("mine.txt")), "only the staged rows go");
    assert!(rows.contains_key(&test_id("mine.txt")), "the row that Ann added stays");
}

/// Final review, T9 N2: the server stops in the middle of a COPY (2 steps). A row that Ann puts into the staged copy root
/// gets no mark: the staging mark of the folder is not a trash mark. So the roll back at the next start keeps her row,
/// and the copy root that holds it, and deletes each other staged row.
#[test]
fn a_row_put_into_a_staged_folder_stays() {
    let dav = DavApp::start_env(|_| {}, &[(COPY_STEPS, "2")]);
    let ann = dav.seeded.ann.clone();
    insert_big_tree(&dav);
    let before: BTreeSet<String> = rows_by_id(&dav, &ann).into_keys().collect();
    let answer =
        send_to(&dav.client(ANN), "COPY", &format!("/dav/files/{ann}/drive/big/"), &format!("/dav/files/{ann}/drive/big-copy/"), &[]);
    assert_eq!(answer.status, 503, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let root = rows.values().find(|row| row["name"] == "big-copy").and_then(|row| row["id"].as_str()).unwrap().to_string();
    assert_eq!(rows[&root]["trashed_at"], STAGING_MARK, "the root is staged");
    insert_rows(&dav, &ann, vec![row_of(&ann, "in-copy.txt", Some(&root), false)]);
    let mine = test_id("in-copy.txt");
    assert_eq!(rows_by_id(&dav, &ann)[&mine]["trashed_at"], Value::Null, "the row takes no staging mark");

    let dav = dav.restart(&[]);
    // The roll back deletes the staged rows, then clears the mark of the root that it keeps (re-review N-a). The end
    // state: the rows before, the root and Ann's row, and the root has no staging mark.
    let rows = dav.sync_rows_until(&ann, "drive/items", |rows| {
        rows.len() <= before.len() + 2 && rows.get(&root).is_none_or(|row| row["trashed_at"] != STAGING_MARK)
    });
    assert!(rows.contains_key(&mine), "Ann's row stays");
    assert!(rows.contains_key(&root), "the copy root holds it, so it stays");
    assert_kept_root_is_reachable(&dav, &rows, &root, Some("in-copy.txt"));
}

/// The copy root `root` that a roll back kept has no mark, so the web list (the rows with no `trashed_at`, as
/// `routes/index.tsx` filters them) shows it. A PROPFIND of `big-copy/` with `Depth: 1` is 207 and lists `child` (a
/// child with no mark).
fn assert_kept_root_is_reachable(dav: &DavApp, rows: &BTreeMap<String, Value>, root: &str, child: Option<&str>) {
    assert_eq!(rows[root]["trashed_at"], Value::Null, "the kept root has no mark: {}", rows[root]);
    let ann = &dav.seeded.ann;
    let answer = dav.client(ANN).send("PROPFIND", &format!("/dav/files/{ann}/drive/big-copy/"), &[("Depth", "1")], b"");
    assert_eq!(answer.status, 207, "the kept root is reachable through DAV: {}", shown(&answer));
    if let Some(child) = child {
        assert!(answer.xml().contains(child), "the kept root lists {child}: {}", shown(&answer));
    }
}

/// The first line of the update guard of the `drive` example; a copy that makes it `return` has no guard of the mark.
const UPDATE_GUARD: &str = "if (user.session.kind === 'server' || values.trashed_at === undefined) return";

/// Fix round 1, I1 (a): on a copy whose app lets a user change the staging mark (the guard of the example is gone), the
/// server stops after each row of a COPY of 250 rows landed (7 steps). Ann puts the copied file `b-0` in the trash on its
/// own (another mark). After the next start the roll back deletes each other staged row (129 files, and `big-sub` with
/// its 118 rows) and keeps `b-0` (it lost the staging mark), and so the copy root, which holds it. A walk that took each
/// row would delete `b-0` with the files of the root before it reads `big-sub`, so the state of two copied rows never
/// comes.
#[test]
fn a_roll_back_keeps_the_rows_that_lost_the_staging_mark() {
    let dav = DavApp::start_env(|app| replace_in(app, "packages/drive/server/index.ts", UPDATE_GUARD, "return"), &[(COPY_STEPS, "7")]);
    let ann = dav.seeded.ann.clone();
    insert_big_tree(&dav);
    let before: BTreeSet<String> = rows_by_id(&dav, &ann).into_keys().collect();
    let answer =
        send_to(&dav.client(ANN), "COPY", &format!("/dav/files/{ann}/drive/big/"), &format!("/dav/files/{ann}/drive/big-copy/"), &[]);
    assert_eq!(answer.status, 503, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    assert_eq!(rows.len(), before.len() + 250, "each row landed");
    let root = rows.values().find(|row| row["name"] == "big-copy").and_then(|row| row["id"].as_str()).unwrap().to_string();
    let kept = child_named(&rows, &root, "b-0");
    let ops = json!([{ "op": "update", "collection": "drive/items", "id": kept, "set": { "trashed_at": 777 } }]);
    let answer = dav.sync_write(&ann, ops);
    assert!(answer["error"].is_null(), "{answer}");

    let dav = dav.restart(&[]);
    // The roll back only deletes, so the count goes down to the end state, and two copied rows are left only at the end.
    // Then it clears the mark of the root that it keeps (re-review N-a).
    let rows = dav.sync_rows_until(&ann, "drive/items", |rows| {
        rows.len() <= before.len() + 2 && rows.get(&root).is_none_or(|row| row["trashed_at"] != STAGING_MARK)
    });
    assert!(
        rows.contains_key(&kept),
        "the row that lost the mark stays: {:?}",
        rows.keys().filter(|id| !before.contains(*id)).collect::<Vec<_>>()
    );
    assert_eq!(rows[&kept]["trashed_at"], 777, "the row that lost the mark stays as Ann left it");
    assert!(rows.contains_key(&root), "the copy root holds it, so it stays");
    // `b-0` is in Ann's trash (her own mark), so the list of the root does not need to show it.
    assert_kept_root_is_reachable(&dav, &rows, &root, None);
}

/// The lines that fix round 1, M2 adds at the start of the `update` hook of the example in a copy: when the last pass of a
/// COPY clears the mark of a `race-` row, the hook puts each later sibling that still has the staging mark in the trash
/// (mark 4242), in the transaction of the clear: a trash between the page read and the clear of that sibling.
const RACE_HOOK: &str = "\n    if (old.trashed_at === 1 && record.trashed_at == null && String(record.name).startsWith('race-')) {\n\
        for (const sibling of await db.find('drive/items', { where: and(eq(item.parent, record.parent), gt(item.id, record.id)) })) {\n\
            if (sibling.trashed_at === 1) await db.update('drive/items', sibling.id, { trashed_at: 4242 })\n\
        }\n\
    }";

/// Fix round 1, M2: the last pass clears the mark with the version of its page read. A row that the user puts in the
/// trash in that window (the hook of [`RACE_HOOK`]) keeps its trash: of the two copied `race-` files, one is visible and
/// the other has the mark 4242.
#[test]
fn a_trash_in_the_last_pass_stays() {
    let update = "hooks.before('drive/items', 'update', async ({ record, old, db }) => {\n    record.updated = Date.now()";
    let dav = DavApp::start_edited(|app| replace_in(app, "packages/drive/server/index.ts", update, &format!("{update}{RACE_HOOK}")), &[]);
    let ann = dav.seeded.ann.clone();
    let folder = test_id("racefolder");
    insert_rows(
        &dav,
        &ann,
        vec![
            row_of(&ann, "racefolder", None, true),
            row_of(&ann, "race-a.txt", Some(&folder), false),
            row_of(&ann, "race-b.txt", Some(&folder), false),
        ],
    );
    let answer = send_to(
        &dav.client(ANN),
        "COPY",
        &format!("/dav/files/{ann}/drive/racefolder/"),
        &format!("/dav/files/{ann}/drive/racecopy/"),
        &[],
    );
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let root = rows.values().find(|row| row["name"] == "racecopy").and_then(|row| row["id"].as_str()).unwrap().to_string();
    let mut marks: Vec<Value> =
        ["race-a.txt", "race-b.txt"].iter().map(|name| rows[&child_named(&rows, &root, name)]["trashed_at"].clone()).collect();
    marks.sort_by_key(Value::to_string);
    assert_eq!(marks, [Value::from(4242), Value::Null], "the trash of the later sibling stays");
}

/// Fix round 1, M3: an entry with no `deletedAt` and no cascade on `parent`. Ann's COPY of `a.txt` onto the folder
/// `Documents/Old` (which holds `in.txt`) with `Overwrite: T` is 204: the walk deletes the old tree, and the name is the
/// copy of `a.txt`.
#[test]
fn an_overwrite_of_a_folder_with_no_cascade() {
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
    let client = dav.client(ANN);
    assert_eq!(client.send("MKCOL", &format!("{}/Old/", docs(&dav)), &[], b"").status, 201);
    assert_eq!(client.send("PUT", &format!("{}/Old/in.txt", docs(&dav)), &[], b"in").status, 201);
    let answer = send_to(&client, "COPY", &format!("{}/Shared/a.txt", docs(&dav)), &format!("{}/Old", docs(&dav)), &[]);
    assert_eq!(answer.status, 204, "{}", shown(&answer));
    let rows = rows_by_name(&dav, &dav.seeded.ann);
    assert!(!rows.contains_key("in.txt"), "the old tree is gone: {rows:?}");
    assert_eq!(rows["Old"]["is_folder"], false, "the name is the copy now");
    assert_eq!(get(&client, &format!("{}/Old", docs(&dav))).body, get(&client, &format!("{}/Shared/a.txt", docs(&dav))).body);
}

/// A copy whose `drive` package refuses each write that would start a `drive-mark` job from the DAV staging mark (1):
/// such a job would clear the rows of a COPY beside its last pass, with no row version (Task 10 fix round 2).
fn no_job_from_the_staging_mark(app: &Path) {
    replace_in(
        app,
        "packages/drive/server/index.ts",
        "await jobs.enqueue('drive-mark', { folder: record.id, from, after: null })",
        "if (from === 1) throw reject('staging_job', 'no job from the staging mark')\n        \
         await jobs.enqueue('drive-mark', { folder: record.id, from, after: null })",
    );
}

/// Task 10 fix round 3 (the drive example): the last pass of a COPY clears the staging mark of each folder, and no
/// folder that loses the mark starts a `drive-mark` job. On a copy that refuses such a job, the COPY of a folder with a
/// folder and a file in it is 201 and each copied row has no mark.
#[test]
fn a_copy_starts_no_job_from_the_staging_mark() {
    let dav = DavApp::start_edited(no_job_from_the_staging_mark, &[]);
    let ann = dav.seeded.ann.clone();
    let (top, sub) = (test_id("stagetop"), test_id("stagesub"));
    insert_rows(
        &dav,
        &ann,
        vec![
            row_of(&ann, "stagetop", None, true),
            row_of(&ann, "stagesub", Some(&top), true),
            row_of(&ann, "staged.txt", Some(&sub), false),
        ],
    );
    let answer =
        send_to(&dav.client(ANN), "COPY", &format!("/dav/files/{ann}/drive/stagetop/"), &format!("/dav/files/{ann}/drive/stagecopy/"), &[]);
    assert_eq!(answer.status, 201, "{}", shown(&answer));
    let rows = rows_by_id(&dav, &ann);
    let root = rows.values().find(|row| row["name"] == "stagecopy").and_then(|row| row["id"].as_str()).unwrap().to_string();
    let copied = tree_of(&rows, &root);
    assert_eq!(copied.len(), 3, "the copy root, the folder and the file");
    for id in &copied {
        assert!(rows[id]["trashed_at"].is_null(), "no mark on {}: {}", rows[id]["name"], rows[id]);
    }
}
