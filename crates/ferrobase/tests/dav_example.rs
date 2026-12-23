//! The example package `drive` (plan dav-2, Task 5; DAV spec section 22): the install of `drive` and of its required peer
//! `dav`, the seed of the drive rows, and the types of the `dav.*` registries.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a line, on a frame or on the end of a process.
#![cfg(unix)]
use crate::common;
use crate::dav_support;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use common::{example_copy, ferrobase, guarded_output};
use dav_support::DavApp;
use ferrobase_sync::test_support::test_id;
use serde_json::{Value, json};

/// The names of `rows` (sync rows of `drive/items`).
fn names(rows: &[Value]) -> BTreeSet<String> {
    rows.iter().map(|row| row["name"].as_str().unwrap_or_default().to_string()).collect()
}

/// E1: the example installs `drive` from its directory, and `dav` as the required peer of `drive` (origin `app`, the
/// log line `rust_package_added_as_peer`); `dav` is active.
#[test]
fn the_example_installs_drive_and_dav() {
    let dav = DavApp::start();
    let output = guarded_output(&mut ferrobase(&["package", "list", "--data", dav.data.path().to_str().unwrap(), "--json"]));
    assert!(output.status.success(), "package list failed: {}", String::from_utf8_lossy(&output.stderr));
    let list: Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = list["packages"].as_array().unwrap();
    let find = |name: &str| packages.iter().find(|row| row["name"] == name).unwrap_or_else(|| panic!("no package {name} in {list}"));
    assert_eq!(find("drive")["kind"], "js", "{list}");
    let rust = find("dav");
    assert_eq!(rust["kind"], "rust", "{list}");
    assert_eq!(rust["origin"], "app", "{list}");
    assert_eq!(rust["state"], "active", "{list}");
    // `drive` needs `dav` too: the one line names the first package of the two, and the install reads the packages in
    // the order of their names.
    assert!(
        dav.seed_log.lines().any(|line| line.contains("the package dav is installed because the package calendar needs it")),
        "no line rust_package_added_as_peer of dav for calendar: {}",
        dav.seed_log
    );
}

/// E2: the seeded ids exist (Ann reads each of them); Bob reads the folder `Shared`, its three files and his own root, not
/// `Documents`; Carl reads no row.
#[test]
fn the_seed_makes_the_drive_rows() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let ann: BTreeSet<String> =
        dav.sync_rows(&seeded.ann, "drive/items").iter().map(|row| row["id"].as_str().unwrap().to_string()).collect();
    for id in [&seeded.ann_root, &seeded.shared_folder, &seeded.file_a] {
        assert!(ann.contains(id), "Ann does not read the seeded row {id}: {ann:?}");
    }
    let bob = dav.sync_rows(&seeded.bob, "drive/items");
    let expected: BTreeSet<String> = ["Shared", "a.txt", "b.txt", "c.pdf", "Bob files"].into_iter().map(String::from).collect();
    assert_eq!(names(&bob), expected);
    let shared = bob.iter().find(|row| row["name"] == "Shared").unwrap();
    assert_eq!(shared["id"], Value::from(seeded.shared_folder.as_str()));
    assert_eq!(shared["parent"], Value::from(seeded.ann_root.as_str()));
    let carl = dav.sync_rows(&seeded.carl, "drive/items");
    assert_eq!(names(&carl), BTreeSet::new());
}

/// The `trashed_at` of each row of `drive/items` that Ann reads, by id, at the first moment that `done` holds for them.
/// The marks below a folder come from the job `drive-mark` after the commit: the wait is on the change frames of the
/// sync socket, and ends at the frame that makes `done` true.
fn marks_when(dav: &DavApp, done: impl Fn(&BTreeMap<String, Value>) -> bool) -> BTreeMap<String, Value> {
    let marks_of = |rows: &BTreeMap<String, Value>| -> BTreeMap<String, Value> {
        rows.iter().map(|(id, row)| (id.clone(), row["trashed_at"].clone())).collect()
    };
    marks_of(&dav.sync_rows_until(&dav.seeded.ann, "drive/items", |rows| done(&marks_of(rows))))
}

/// The seed id of `key` of the drive seed.
fn seeded_row(key: &str) -> String {
    ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, key).unwrap()
}

/// True when each id of `ids` has the mark `mark` in `marks`.
fn all_marked(marks: &BTreeMap<String, Value>, ids: &[String], mark: &Value) -> bool {
    ids.iter().all(|id| marks.get(id) == Some(mark))
}

/// An update of one field of one row of `drive/items` by Ann, which must pass.
fn ann_sets(dav: &DavApp, id: &str, field: &str, value: Value) {
    let ops = serde_json::json!([{ "op": "update", "collection": "drive/items", "id": id, "set": { field: value } }]);
    let answer = dav.sync_write(&dav.seeded.ann, ops);
    assert!(answer["error"].is_null(), "the write of {field} on {id} failed: {answer}");
}

/// E4 (ruling 13): a folder that goes to the trash marks each row below it, at all levels, with its time; a row that
/// already has a mark keeps it. A restore of the folder clears only the rows with the folder's time.
#[test]
fn a_trash_of_a_folder_marks_the_rows_below_it() {
    let dav = DavApp::start();
    let b_txt = seeded_row("b.txt");
    ann_sets(&dav, &b_txt, "trashed_at", Value::from(500));
    ann_sets(&dav, &dav.seeded.ann_root, "trashed_at", Value::from(1000));
    let tree: Vec<String> = ["documents", "shared", "a.txt", "c.pdf"].map(seeded_row).to_vec();
    let marks = marks_when(&dav, |marks| all_marked(marks, &tree, &Value::from(1000)));
    assert_eq!(marks[&b_txt], Value::from(500), "{marks:?}");
    ann_sets(&dav, &dav.seeded.ann_root, "trashed_at", Value::Null);
    let marks = marks_when(&dav, |marks| all_marked(marks, &tree, &Value::Null));
    assert_eq!(marks[&b_txt], Value::from(500), "{marks:?}");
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

/// The error of a write of one update by `user_id`: the `error` of its `writeResult`.
fn update_error(dav: &DavApp, user_id: &str, id: &str, set: Value) -> Value {
    let ops = json!([{ "op": "update", "collection": "drive/items", "id": id, "set": set }]);
    dav.sync_write(user_id, ops)["error"].clone()
}

/// E5 (review I1): a chain of 10 folders below a root goes to the trash and comes out of it. Each row of the chain gets
/// the mark and loses it.
#[test]
fn a_chain_of_ten_folders_trashes_and_restores() {
    let dav = DavApp::start();
    let mut rows = vec![ann_row(&dav, "chain-0", None, true)];
    for level in 1..=10 {
        let parent = test_id(&format!("chain-{}", level - 1));
        rows.push(ann_row(&dav, &format!("chain-{level}"), Some(&parent), true));
    }
    insert_rows(&dav, &dav.seeded.ann, rows);
    let root = test_id("chain-0");
    let chain: Vec<String> = (0..=10).map(|level| test_id(&format!("chain-{level}"))).collect();
    assert_eq!(update_error(&dav, &dav.seeded.ann, &root, json!({ "trashed_at": 2000 })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &chain, &Value::from(2000)));
    assert_eq!(update_error(&dav, &dav.seeded.ann, &root, json!({ "trashed_at": null })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &chain, &Value::Null));
}

/// E6 (review I2): a user cannot put a row into a folder of another user. Carl's insert into Ann's `Documents` is
/// `rule_denied`; the twin, Ann's insert, passes.
#[test]
fn a_user_cannot_write_into_a_folder_of_another_user() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let row = json!({ "id": test_id("carl-in-ann"), "name": "x.txt", "is_folder": false, "owner": seeded.carl, "parent": seeded.ann_root });
    let answer = dav.sync_write(&seeded.carl, json!([{ "op": "insert", "collection": "drive/items", "row": row }]));
    assert_eq!(answer["error"]["code"], "rule_denied", "{answer}");
    let answer = dav.sync_write(
        &seeded.ann,
        json!([{ "op": "insert", "collection": "drive/items", "row": ann_row(&dav, "ann-in-ann", Some(&seeded.ann_root), false) }]),
    );
    assert!(answer["error"].is_null(), "{answer}");
}

/// E7 (review I2): a `writer` share lets a user change a row, but not take it: Carl, a writer of `Shared`, renames
/// `a.txt`, and his update of its `owner` is `rule_denied`.
#[test]
fn a_writer_cannot_take_a_row() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let share = json!({ "id": test_id("carl-writes"), "item": seeded.shared_folder, "user": seeded.carl, "role": "writer" });
    let answer = dav.sync_write(&seeded.ann, json!([{ "op": "insert", "collection": "drive/shares", "row": share }]));
    assert!(answer["error"].is_null(), "{answer}");
    assert_eq!(update_error(&dav, &seeded.carl, &seeded.file_a, json!({ "name": "renamed.txt" })), Value::Null);
    let denied = update_error(&dav, &seeded.carl, &seeded.file_a, json!({ "owner": seeded.carl }));
    assert_eq!(denied["code"], "rule_denied", "{denied}");
    let rows = dav.sync_rows(&seeded.ann, "drive/items");
    let file = rows.iter().find(|row| row["id"] == seeded.file_a.as_str()).unwrap();
    assert_eq!(file["owner"], Value::from(seeded.ann.as_str()));
    assert_eq!(file["name"], "renamed.txt");
}

/// E8 (fix round 2, coordinator ruling R1): a tree of 250 rows (2 folder levels, more than one page of a run of the job)
/// goes to the trash and comes out of it through one sync write each. The user's write marks the folder; the job marks
/// the rest, page by page and level by level. Each of the 250 rows ends marked, then clear. A trash and a restore that
/// come before the job ends leave the tree clear; a restore and a trash leave it marked.
#[test]
fn a_tree_of_any_size_goes_to_the_trash_and_back() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    let root = test_id("big");
    // A test id name has at most 12 bytes.
    let middle = test_id("big-sub");
    let mut rows = vec![ann_row(&dav, "big", None, true), ann_row(&dav, "big-sub", Some(&root), true)];
    rows.extend((0..130).map(|index| ann_row(&dav, &format!("b-{index}"), Some(&root), false)));
    rows.extend((0..118).map(|index| ann_row(&dav, &format!("bs-{index}"), Some(&middle), false)));
    assert_eq!(rows.len(), 250);
    let tree: Vec<String> = rows.iter().map(|row| row["id"].as_str().unwrap().to_string()).collect();
    insert_rows(&dav, &ann, rows);

    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": 3000 })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &tree, &Value::from(3000)));
    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": null })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &tree, &Value::Null));

    // A trash and a restore at once: the jobs of both end with the tree clear (the last write).
    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": 3100 })), Value::Null);
    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": null })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &tree, &Value::Null));
    // A restore and a trash at once (the reverse): the tree ends with the mark of the last write.
    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": 3200 })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &tree, &Value::from(3200)));
    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": null })), Value::Null);
    assert_eq!(update_error(&dav, &ann, &root, json!({ "trashed_at": 3300 })), Value::Null);
    marks_when(&dav, |marks| all_marked(marks, &tree, &Value::from(3300)));
}

/// E9 (review M1): a row that is created in a folder in the trash, or moved into one, gets the folder's mark.
#[test]
fn a_row_put_into_a_trashed_folder_gets_its_mark() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    insert_rows(&dav, &seeded.ann, vec![ann_row(&dav, "loose.txt", None, false)]);
    ann_sets(&dav, &seeded.ann_root, "trashed_at", Value::from(4000));
    // `Shared` gets its mark from the job; the rows below it are put there after that.
    marks_when(&dav, |marks| all_marked(marks, std::slice::from_ref(&seeded.shared_folder), &Value::from(4000)));
    insert_rows(&dav, &seeded.ann, vec![ann_row(&dav, "late.txt", Some(&seeded.shared_folder), false)]);
    assert_eq!(update_error(&dav, &seeded.ann, &test_id("loose.txt"), json!({ "parent": seeded.shared_folder })), Value::Null);
    let marks = dav.sync_rows(&seeded.ann, "drive/items");
    let mark = |id: &str| marks.iter().find(|row| row["id"] == id).map(|row| row["trashed_at"].clone());
    assert_eq!(mark(&test_id("late.txt")), Some(Value::from(4000)), "a row created in the folder");
    assert_eq!(mark(&test_id("loose.txt")), Some(Value::from(4000)), "a row moved into the folder");
}

/// E11 (re-review N2): a row that went to the trash on its own, inside a folder that went to the trash after it, stays in
/// the trash when a user restores it alone: it gets the folder's mark. When the folder comes back, the row comes back.
#[test]
fn a_row_restored_alone_in_a_trashed_folder_stays_hidden() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let a_txt = seeded.file_a.clone();
    ann_sets(&dav, &a_txt, "trashed_at", Value::from(500));
    ann_sets(&dav, &seeded.shared_folder, "trashed_at", Value::from(5000));
    let others = [seeded_row("b.txt"), seeded_row("c.pdf")];
    let marks = marks_when(&dav, |marks| all_marked(marks, &others, &Value::from(5000)));
    assert_eq!(marks[&a_txt], Value::from(500), "a.txt keeps its own mark");
    ann_sets(&dav, &a_txt, "trashed_at", Value::Null);
    let marks = marks_when(&dav, |marks| marks.get(&a_txt) != Some(&Value::from(500)));
    assert_eq!(marks[&a_txt], Value::from(5000), "a.txt gets the folder's mark, not null");
    ann_sets(&dav, &seeded.shared_folder, "trashed_at", Value::Null);
    let all = [a_txt, seeded_row("b.txt"), seeded_row("c.pdf")];
    marks_when(&dav, |marks| all_marked(marks, &all, &Value::Null));
}

/// E12 (final review, T9 N1): a user cannot set the staging mark of a DAV COPY (1): no user can clear it later, so the
/// row would stay hidden for good. Ann's update of `a.txt` to `trashed_at: 1` and her insert of a row with it are
/// `rejected` with the reason `dav_staging_mark`; the twin, an update to `trashed_at: 2`, passes.
#[test]
fn a_user_cannot_set_the_staging_mark() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let refused = update_error(&dav, &seeded.ann, &seeded.file_a, json!({ "trashed_at": 1 }));
    assert_eq!((&refused["code"], &refused["reason"]), (&json!("rejected"), &json!("dav_staging_mark")), "{refused}");
    let mut row = ann_row(&dav, "staged.txt", Some(&seeded.ann_root), false);
    row["trashed_at"] = Value::from(1);
    let answer = dav.sync_write(&seeded.ann, json!([{ "op": "insert", "collection": "drive/items", "row": row }]));
    let refused = &answer["error"];
    assert_eq!((&refused["code"], &refused["reason"]), (&json!("rejected"), &json!("dav_staging_mark")), "{answer}");
    assert_eq!(update_error(&dav, &seeded.ann, &seeded.file_a, json!({ "trashed_at": 2 })), Value::Null);
}

/// E10 (review C3): `drive.sizes` gives the size of each file that the caller reads, and nothing for a row that the caller
/// cannot read or a folder; arguments of another form are `invalid_ids`.
#[test]
fn drive_sizes_gives_the_sizes_that_the_caller_reads() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    let asset = |name: &str| std::fs::metadata(Path::new(common::EXAMPLE).join("packages/drive/seed-assets").join(name)).unwrap().len();
    let row = |key: &str| ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, key).unwrap();
    let ids = [row("a.txt"), row("b.txt"), row("c.pdf"), seeded.ann_root.clone(), row("bob-files")];
    let answer = dav.sync_call(&seeded.bob, "drive.sizes", json!({ "ids": ids }));
    assert_eq!(answer["ok"], true, "{answer}");
    let expected = json!({ row("a.txt"): asset("a.txt"), row("b.txt"): asset("b.txt"), row("c.pdf"): asset("c.pdf") });
    assert_eq!(answer["value"], expected, "Bob gets the three files of Shared, not Documents (hidden) and not his folder");
    let carl = dav.sync_call(&seeded.carl, "drive.sizes", json!({ "ids": ids }));
    assert_eq!(carl["value"], json!({}), "Carl reads no row: {carl}");
    let many: Vec<String> = (0..201).map(|index| test_id(&format!("id-{index}"))).collect();
    for args in [Value::Null, json!("x"), json!({}), json!({ "ids": "x" }), json!({ "ids": [1] }), json!({ "ids": many })] {
        let refused = dav.sync_call(&seeded.bob, "drive.sizes", args.clone());
        assert_eq!(refused["error"]["code"], "rejected", "{args}: {refused}");
        assert_eq!(refused["error"]["reason"], "invalid_ids", "{args}: {refused}");
    }
}

/// E3: `ferrobase types` writes the registries of `dav` into the env file of `drive` (a package with the peer `dav`), and
/// no `dav.` into the env file of `notes` (no such peer).
#[test]
fn the_types_name_the_dav_registries() {
    let app = example_copy();
    let output = guarded_output(&mut ferrobase(&["types", "--app", app.path().to_str().unwrap()]));
    assert!(output.status.success(), "types failed: {}", String::from_utf8_lossy(&output.stderr));
    let drive = std::fs::read_to_string(app.path().join("packages/drive/server/ferrobase-env.d.ts")).unwrap();
    assert!(drive.contains("// The registries of the Rust package dav.\n"), "{drive}");
    assert!(drive.contains("'dav.files'"), "{drive}");
    let notes = std::fs::read_to_string(app.path().join("packages/notes/server/ferrobase-env.d.ts")).unwrap();
    assert!(!notes.contains("dav."), "{notes}");
}

/// The allow table of `packages/notes/lib/emoji/normalize.ts`, as its text stands in the source and in the web output.
const EMOJI_TABLE: &str = "1f44d+ 1f44e+ 1f64f+ 270c-fe0f+ 2764-fe0f 1f602 1f389 1f62e 1f622 1f440 2705 1f525";

/// The answer of the public route `POST /api/<package>/emoji` for `value`: the canonical form of the emoji, or null.
fn normalized(dav: &DavApp, package: &str, value: &str) -> Value {
    let url = format!("{}/api/{package}/emoji", dav.server.url);
    let body = json!({ "value": value }).to_string();
    let (status, answer) = match ureq::post(&url).set("Content-Type", "application/json").send_string(&body) {
        Ok(response) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Status(status, response)) => (status, response.into_string().unwrap()),
        Err(error) => panic!("{url}: {error}"),
    };
    assert_eq!(status, 200, "{url}: {answer}");
    serde_json::from_str::<Value>(&answer).unwrap()["emoji"].clone()
}

/// Plan package-imports, Task 8 (spec 14.4): `notes` publishes its emoji normalizer through the `exports` of its
/// `package.json`. Its own server code and client route import it by the own npm name, and the server code and a client
/// route of `drive` (a package with the required peer `notes`) import it by the entry `@ferrobase-example/notes/lib/emoji/
/// normalize`. Both server routes give the canonical form, and the web output holds one copy of the module.
#[test]
fn the_example_shares_the_emoji_normalizer() {
    let dav = DavApp::start();
    for package in ["drive", "notes"] {
        assert_eq!(normalized(&dav, package, "❤"), json!("❤\u{fe0f}"), "{package}: the heart gets U+FE0F");
        assert_eq!(normalized(&dav, package, "❤\u{fe0f}"), json!("❤\u{fe0f}"), "{package}: the canonical heart stays");
        assert_eq!(normalized(&dav, package, "✌\u{fe0f}\u{1f3fd}"), json!("✌\u{1f3fd}"), "{package}: a tone absorbs U+FE0F");
        assert_eq!(normalized(&dav, package, "❤\u{1f3fd}"), Value::Null, "{package}: the heart takes no tone");
        assert_eq!(normalized(&dav, package, "not an emoji"), Value::Null, "{package}: text is no emoji");
    }
    let mut copies = 0;
    for entry in std::fs::read_dir(dav.data.path().join("build/assets")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|extension| extension == "js") {
            copies += std::fs::read_to_string(&path).unwrap().matches(EMOJI_TABLE).count();
        }
    }
    assert_eq!(copies, 1, "the routes of notes and drive share one copy of the allow table");
}
