//! The example package `drive` (plan dav-2, Task 5; DAV spec section 22): the install of `drive` and of its required peer
//! `dav`, the seed of the drive rows, and the types of the `dav.*` registries.
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a line, on a frame or on the end of a process.
#![cfg(unix)]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[allow(dead_code, reason = "the harness of all the DAV tests; this file uses a part of it")]
mod dav_support;

use std::collections::BTreeSet;

use common::{example_copy, ferrobase, guarded_output};
use dav_support::DavApp;
use serde_json::Value;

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
