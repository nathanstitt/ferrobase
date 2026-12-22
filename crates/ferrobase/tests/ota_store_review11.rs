//! The review of Task 11 (the probes of `probes11_store.rs`, kept as tests): how the update store handles links, extra
//! entries, bad ids, an unreadable directory, a bundle that does not copy, a damaged update in the store, and imports at
//! the same time from 16 threads and 8 processes.
use crate::ota_support;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use ferrobase::ota::{OtaError, PlainJs, Store};
use ferrobase_build::update_id;
use ota_support::{hbc_bundle, plain_bundle, write_manifest};

const FP: &str = "5e9a21c0075632d98638";

/// The store of `data` with the record `"all"` for [`FP`]: an iOS import needs the record of its fingerprint (Task 13).
fn open_store(data: &Path) -> Store {
    let store = Store::open(data);
    store.register_ios_binary(FP, &ferrobase_build::LinkedSet::All).unwrap();
    store
}

/// `ok <copied>` or `err <code>`, and the message.
fn show<T: std::fmt::Debug>(result: Result<T, OtaError>) -> (String, String) {
    match result {
        Ok(value) => (format!("ok {value:?}"), String::new()),
        Err(error) => (format!("err {}", error.code()), error.to_string()),
    }
}

fn names(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else { return vec![] };
    let mut found: Vec<String> = read.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    found.sort();
    found
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

/// A work directory with a bundle `b` of the platform `ios`.
fn bundle() -> (tempfile::TempDir, std::path::PathBuf, String) {
    let work = ferrobase_testlog::private_tempdir();
    let b = work.path().join("b");
    std::fs::create_dir_all(&b).unwrap();
    let native = hbc_bundle(&b, "ios", Some(FP), "one", 99);
    let id = update_id(&native).unwrap();
    (work, b, id)
}

fn import(store: &Store, bundle: &Path) -> (String, String) {
    show(store.import(bundle, PlainJs::Refuse).map(|imported| imported.copied))
}

#[test]
fn a_leftover_temporary_directory_does_not_stop_an_import() {
    let (work, b, _) = bundle();
    let store = open_store(&work.path().join("data"));
    std::fs::create_dir_all(store.root().join("tmp-0000000000000000/assets")).unwrap();
    std::fs::write(store.root().join("tmp-0000000000000000/bundle.hbc"), "half").unwrap();
    assert_eq!(import(&store, &b).0, "ok true");
    // A plain JavaScript bundle still needs the test flag.
    let plain = work.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    plain_bundle(&plain, "ios", Some(FP), "plain");
    assert_eq!(import(&store, &plain).0, "err plain_js_refused");
}

/// A damaged update in the store (a power loss after the rename: a short file) is never repaired on a read, and an
/// import of the same id deletes it and imports again (Review 11, item 1).
#[test]
fn an_import_replaces_an_update_of_the_store_that_does_not_verify() {
    let (work, b, id) = bundle();
    let store = open_store(&work.path().join("data"));
    assert_eq!(import(&store, &b).0, "ok true");
    let launch = store.update_dir(&id).join("bundle.hbc");
    let bytes = std::fs::read(&launch).unwrap();
    std::fs::write(&launch, &bytes[..bytes.len() / 2]).unwrap();
    let (result, message) = show(store.verify_update(&id).map(|_| ()));
    assert_eq!(result, "err ota_store_invalid", "{message}");
    // The read changed nothing.
    assert_eq!(std::fs::read(&launch).unwrap().len(), bytes.len() / 2);
    assert_eq!(import(&store, &b).0, "ok true");
    assert_eq!(show(store.verify_update(&id).map(|_| ())).0, "ok ()");
    assert_eq!(std::fs::read(&launch).unwrap(), bytes);
    // A link at updates/<id> does not verify either: an import replaces it with a directory.
    let other = open_store(&work.path().join("other"));
    assert_eq!(import(&other, &b).0, "ok true");
    let linked = open_store(&work.path().join("linked"));
    std::fs::create_dir_all(linked.root().join("updates")).unwrap();
    symlink(other.update_dir(&id), linked.update_dir(&id)).unwrap();
    let (result, message) = show(linked.verify_update(&id).map(|_| ()));
    assert_eq!(result, "err ota_store_invalid", "{message}");
    assert_eq!(import(&linked, &b).0, "ok true");
    assert!(!std::fs::symlink_metadata(linked.update_dir(&id)).unwrap().file_type().is_symlink());
    assert_eq!(show(other.verify_update(&id).map(|_| ())).0, "ok ()", "the link's target is not touched");
}

/// `updates/` must be a directory of the store, not a link to another place (Review 11, item 6).
#[test]
fn a_link_at_the_updates_directory_is_refused() {
    let (work, b, id) = bundle();
    let store = open_store(&work.path().join("data"));
    std::fs::create_dir_all(store.root()).unwrap();
    std::fs::create_dir_all(work.path().join("elsewhere")).unwrap();
    symlink(work.path().join("elsewhere"), store.root().join("updates")).unwrap();
    let (result, message) = import(&store, &b);
    assert_eq!(result, "err ota_store_invalid", "{message}");
    assert!(message.contains("updates") && message.contains("symlink"), "{message}");
    assert!(names(&work.path().join("elsewhere")).is_empty(), "nothing is written through the link");
    assert_eq!(show(store.verify_update(&id).map(|_| ())).0, "err ota_store_invalid");
}

#[test]
fn a_link_in_the_bundle_is_refused() {
    let (work, b, _) = bundle();
    std::fs::copy(b.join("assets/a.png"), work.path().join("real.png")).unwrap();
    std::fs::remove_file(b.join("assets/a.png")).unwrap();
    symlink(work.path().join("real.png"), b.join("assets/a.png")).unwrap();
    assert_eq!(import(&open_store(&work.path().join("d")), &b).0, "err ota_bundle_invalid");
    let (work, b, _) = bundle();
    std::fs::rename(b.join("assets"), work.path().join("real")).unwrap();
    symlink(work.path().join("real"), b.join("assets")).unwrap();
    assert_eq!(import(&open_store(&work.path().join("d")), &b).0, "err ota_bundle_invalid");
}

/// A bundle whose copy does not verify is the bundle's fault: `ota_bundle_invalid`, naming the bundle and the file, not
/// a temporary directory of the store (Review 11, item 3).
#[test]
fn a_bundle_whose_copy_does_not_verify_is_ota_bundle_invalid() {
    let (work, b, _) = bundle();
    let mut native = ferrobase_build::read_native_manifest(&b).unwrap();
    std::fs::write(b.join("manifest.json"), "x").unwrap();
    native.files.insert(
        "manifest.json".into(),
        ferrobase_build::FileEntry { bytes: 1, sha256: "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881".into() },
    );
    write_manifest(&b, &native);
    let store = open_store(&work.path().join("d"));
    let (result, message) = import(&store, &b);
    assert_eq!(result, "err ota_bundle_invalid", "{message}");
    assert!(message.contains(&b.display().to_string()) && message.contains("manifest.json"), "{message}");
    assert!(!message.contains("tmp-"), "{message}");
    assert_eq!(names(store.root()), ["binaries", "generation", "index.json", "lock", "updates"], "no temporary directory is left");
}

#[test]
fn two_paths_that_differ_only_by_case_are_refused() {
    let (work, b, _) = bundle();
    let mut native = ferrobase_build::read_native_manifest(&b).unwrap();
    let entry = native.files["assets/a.png"].clone();
    std::fs::write(b.join("assets/A.png"), std::fs::read(b.join("assets/a.png")).unwrap()).unwrap();
    if names(&b.join("assets")).len() == 2 {
        native.files.insert("assets/A.png".into(), entry);
        write_manifest(&b, &native);
        assert_eq!(import(&open_store(&work.path().join("d")), &b).0, "err ota_bundle_invalid");
    } else {
        // A file system that ignores case holds one file: nothing to test here.
        assert_eq!(names(&b.join("assets")), ["a.png"]);
    }
}

/// An update of the store holds its files, `native.json` and `manifest.json`, and nothing else: no extra file, no empty
/// extra directory (Review 11, item 7), no link in place of a file.
#[test]
fn an_update_with_an_extra_entry_or_a_link_does_not_verify() {
    let (work, b, id) = bundle();
    let store = open_store(&work.path().join("d"));
    store.import(&b, PlainJs::Refuse).unwrap();
    std::fs::create_dir_all(store.update_dir(&id).join("extra/dir")).unwrap();
    let (result, message) = show(store.verify_update(&id).map(|_| ()));
    assert_eq!(result, "err ota_store_invalid", "{message}");
    assert!(message.contains("extra"), "{message}");
    std::fs::write(store.update_dir(&id).join("extra/dir/f"), "x").unwrap();
    assert_eq!(show(store.verify_update(&id).map(|_| ())).0, "err ota_store_invalid");

    let (work, b, id) = bundle();
    let store = open_store(&work.path().join("d"));
    store.import(&b, PlainJs::Refuse).unwrap();
    for name in ["native.json", "manifest.json"] {
        let file = store.update_dir(&id).join(name);
        let copy = work.path().join(name);
        std::fs::copy(&file, &copy).unwrap();
        std::fs::remove_file(&file).unwrap();
        symlink(&copy, &file).unwrap();
        assert_eq!(show(store.verify_update(&id).map(|_| ())).0, "err ota_store_invalid", "{name}");
        std::fs::remove_file(&file).unwrap();
        std::fs::copy(&copy, &file).unwrap();
    }
    assert_eq!(show(store.verify_update(&id).map(|_| ())).0, "ok ()");
}

#[test]
fn an_id_that_is_no_update_id_or_not_in_the_store_is_unknown() {
    let (work, b, id) = bundle();
    let store = open_store(&work.path().join("d"));
    store.import(&b, PlainJs::Refuse).unwrap();
    for bad in ["../x", "", "ABCDEF0123456789ABCDEF0123456789", "0123456789abcdef0123456789abcdef", "/etc", "a/../../b"] {
        assert_eq!(show(store.verify_update(bad).map(|_| ())).0, "err ota_unknown_update", "{bad:?}");
    }
    // A copy of an update under another id does not verify.
    let other = "0123456789abcdef0123456789abcdef";
    copy_tree(&store.update_dir(&id), &store.update_dir(other));
    assert_eq!(show(store.verify_update(other).map(|_| ())).0, "err ota_store_invalid");
}

/// Only a missing update is unknown: an update directory that cannot be read is an I/O error (Review 11, item 4).
#[test]
fn an_updates_directory_that_cannot_be_read_is_an_io_error() {
    let (work, b, id) = bundle();
    let store = open_store(&work.path().join("d"));
    store.import(&b, PlainJs::Refuse).unwrap();
    let updates = store.root().join("updates");
    std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o000)).unwrap();
    // A superuser reads the directory all the same: then there is nothing to test.
    let readable = std::fs::read_dir(&updates).is_ok();
    let verified = show(store.verify_update(&id).map(|_| ()));
    let imported = import(&store, &b);
    std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !readable {
        assert_eq!(verified.0, "err io_error", "{}", verified.1);
        assert_eq!(imported.0, "err io_error", "{}", imported.1);
    }
    assert_eq!(show(store.verify_update(&id).map(|_| ())).0, "ok ()");
}

#[test]
fn imports_from_16_threads_and_8_processes_copy_once() {
    let (work, b, id) = bundle();
    let data = work.path().join("data");
    let results: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let (b, data) = (b.clone(), data.clone());
                ferrobase_log::spawn_scoped(scope, move || import(&open_store(&data), &b).0)
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| *r == "ok true").count(), 1, "{results:?}");
    assert_eq!(results.iter().filter(|r| *r == "ok false").count(), 15, "{results:?}");
    assert_eq!(names(&data.join("ota")), ["binaries", "generation", "index.json", "lock", "updates"]);
    assert_eq!(names(&data.join("ota/updates")), std::slice::from_ref(&id));

    let data = work.path().join("processes");
    let exe = std::env::current_exe().unwrap();
    let children: Vec<_> = (0..8)
        .map(|_| {
            std::process::Command::new(&exe)
                .args(["--exact", "ota_store_review11::one_import_of_a_child_process", "--nocapture", "--test-threads=1"])
                .env("REVIEW11_BUNDLE", &b)
                .env("REVIEW11_DATA", &data)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let lines: Vec<String> = children
        .into_iter()
        .flat_map(|child| {
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|l| l.split_once("CHILD ").map(|(_, r)| r.to_string()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(lines.len(), 8, "{lines:?}");
    assert_eq!(lines.iter().filter(|r| *r == "ok true").count(), 1, "{lines:?}");
    assert_eq!(lines.iter().filter(|r| *r == "ok false").count(), 7, "{lines:?}");
    assert_eq!(names(&data.join("ota/updates")), [id]);
}

/// The import of one child process of `imports_from_16_threads_and_8_processes_copy_once` (it does nothing alone).
#[test]
fn one_import_of_a_child_process() {
    let (Some(b), Some(data)) = (std::env::var_os("REVIEW11_BUNDLE"), std::env::var_os("REVIEW11_DATA")) else { return };
    println!("CHILD {}", import(&open_store(Path::new(&data)), Path::new(&b)).0);
}
