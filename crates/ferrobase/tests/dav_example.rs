//! The example package `drive` (plan dav-2, Task 5; DAV spec section 22): the install of `drive` and of its required peer
//! `dav`, the seed of the drive rows, and the types of the `dav.*` registries.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a line, on a frame or on the end of a process.
#![cfg(unix)]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[allow(dead_code, reason = "the harness of all the DAV tests; this file uses a part of it")]
mod dav_support;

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
    assert!(
        dav.seed_log.lines().any(|line| line.contains("rust_package_added_as_peer") && line.contains("dav") && line.contains("drive")),
        "no line rust_package_added_as_peer of dav for drive: {}",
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

/// The `trashed_at` of each row of `drive/items` that Ann reads, by name.
fn trash_marks(dav: &DavApp) -> std::collections::BTreeMap<String, Value> {
    dav.sync_rows(&dav.seeded.ann, "drive/items")
        .into_iter()
        .map(|row| (row["name"].as_str().unwrap().to_string(), row["trashed_at"].clone()))
        .collect()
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
    let b_txt = ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, "b.txt").unwrap();
    ann_sets(&dav, &b_txt, "trashed_at", Value::from(500));
    ann_sets(&dav, &dav.seeded.ann_root, "trashed_at", Value::from(1000));
    let marks = trash_marks(&dav);
    for name in ["Documents", "Shared", "a.txt", "c.pdf"] {
        assert_eq!(marks[name], Value::from(1000), "the mark of {name}: {marks:?}");
    }
    assert_eq!(marks["b.txt"], Value::from(500), "{marks:?}");
    ann_sets(&dav, &dav.seeded.ann_root, "trashed_at", Value::Null);
    let marks = trash_marks(&dav);
    for name in ["Documents", "Shared", "a.txt", "c.pdf"] {
        assert_eq!(marks[name], Value::Null, "the mark of {name} after the restore: {marks:?}");
    }
    assert_eq!(marks["b.txt"], Value::from(500), "{marks:?}");
}

/// `MAX_TREE_ROWS` of `example/packages/drive/server/index.ts`: the most rows that one trash or restore writes.
const MAX_TREE_ROWS: usize = 100;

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

/// The `trashed_at` of each row of `drive/items` that Ann reads, by id.
fn marks_by_id(dav: &DavApp) -> BTreeMap<String, Value> {
    dav.sync_rows(&dav.seeded.ann, "drive/items")
        .into_iter()
        .map(|row| (row["id"].as_str().unwrap().to_string(), row["trashed_at"].clone()))
        .collect()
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
    assert_eq!(update_error(&dav, &dav.seeded.ann, &root, json!({ "trashed_at": 2000 })), Value::Null);
    let marks = marks_by_id(&dav);
    for level in 0..=10 {
        assert_eq!(marks[&test_id(&format!("chain-{level}"))], Value::from(2000), "level {level} after the trash");
    }
    assert_eq!(update_error(&dav, &dav.seeded.ann, &root, json!({ "trashed_at": null })), Value::Null);
    let marks = marks_by_id(&dav);
    for level in 0..=10 {
        assert_eq!(marks[&test_id(&format!("chain-{level}"))], Value::Null, "level {level} after the restore");
    }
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

/// E8 (review C1, C2): the size edge of a trash. A folder with MAX_TREE_ROWS rows below it goes to the trash and comes
/// out of it; a folder with one row more is refused with `drive_tree_too_large`, and no row changes.
#[test]
fn a_trash_of_more_than_the_limit_is_refused_and_changes_nothing() {
    let dav = DavApp::start();
    let ann = dav.seeded.ann.clone();
    for (key, size) in [("edge", MAX_TREE_ROWS), ("over", MAX_TREE_ROWS + 1)] {
        let folder = test_id(key);
        let mut rows = vec![ann_row(&dav, key, None, true)];
        rows.extend((0..size).map(|index| ann_row(&dav, &format!("{key}-{index}"), Some(&folder), false)));
        insert_rows(&dav, &ann, rows);
    }
    let edge = test_id("edge");
    assert_eq!(update_error(&dav, &ann, &edge, json!({ "trashed_at": 3000 })), Value::Null);
    let marks = marks_by_id(&dav);
    assert!((0..MAX_TREE_ROWS).all(|index| marks[&test_id(&format!("edge-{index}"))] == 3000), "the edge rows are marked");
    assert_eq!(update_error(&dav, &ann, &edge, json!({ "trashed_at": null })), Value::Null);
    let marks = marks_by_id(&dav);
    assert!((0..MAX_TREE_ROWS).all(|index| marks[&test_id(&format!("edge-{index}"))].is_null()), "the edge rows are restored");

    let over = test_id("over");
    let refused = update_error(&dav, &ann, &over, json!({ "trashed_at": 3000 }));
    assert_eq!(refused["code"], "rejected", "{refused}");
    assert_eq!(refused["reason"], "drive_tree_too_large", "{refused}");
    let marks = marks_by_id(&dav);
    assert!(marks[&over].is_null(), "the folder is not in the trash");
    assert!((0..=MAX_TREE_ROWS).all(|index| marks[&test_id(&format!("over-{index}"))].is_null()), "no row below it changed");
}

/// E9 (review M1): a row that is created in a folder in the trash, or moved into one, gets the folder's mark.
#[test]
fn a_row_put_into_a_trashed_folder_gets_its_mark() {
    let dav = DavApp::start();
    let seeded = &dav.seeded;
    insert_rows(&dav, &seeded.ann, vec![ann_row(&dav, "loose.txt", None, false)]);
    ann_sets(&dav, &seeded.ann_root, "trashed_at", Value::from(4000));
    insert_rows(&dav, &seeded.ann, vec![ann_row(&dav, "late.txt", Some(&seeded.shared_folder), false)]);
    assert_eq!(update_error(&dav, &seeded.ann, &test_id("loose.txt"), json!({ "parent": seeded.shared_folder })), Value::Null);
    let marks = marks_by_id(&dav);
    assert_eq!(marks[&test_id("late.txt")], Value::from(4000), "a row created in the folder");
    assert_eq!(marks[&test_id("loose.txt")], Value::from(4000), "a row moved into the folder");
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
