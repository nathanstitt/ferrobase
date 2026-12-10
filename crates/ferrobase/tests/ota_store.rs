//! The update store (spec `docs/specs/2026-12-07-build-5c-ota-design.md`, section 8): its layout, the import of a
//! bundle and the verification of an update. Bundles are made by the test: no app, no binary, no compiler.
#[path = "common/ota.rs"]
mod ota_support;

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use ferrobase::ota::{MAX_FILES, OtaError, PlainJs, Store};
use ferrobase_build::{FileEntry, Platform, update_id, update_manifest, update_manifest_json};
use ota_support::{asset_path, hbc_bundle, plain_bundle, write_manifest};

const FINGERPRINT: &str = "5e9a21c0075632d98638";
const OTHER_FINGERPRINT: &str = "0123456789abcdef0123";

/// The entries of `<store>/updates`, sorted.
fn updates(store: &Store) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(store.root().join("updates")) else { return vec![] };
    let mut names: Vec<String> = read.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The entries of the store root whose name starts with `tmp-`.
fn leftovers(store: &Store) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(store.root()) else { return vec![] };
    read.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("tmp-")).collect()
}

fn bundle_dir(work: &Path) -> std::path::PathBuf {
    let dir = work.join("bundle");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_import_copies_the_bundle_and_writes_the_manifest() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    let native = hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    let store = Store::open(&work.path().join("data"));
    assert_eq!(store.root(), work.path().join("data/ota"));
    let imported = store.import(&bundle, PlainJs::Refuse).unwrap();
    let id = update_id(&native).unwrap();
    assert_eq!(imported.update_id, id);
    assert!(imported.copied);
    assert_eq!(imported.bundle_id, native.bundle_id);
    assert_eq!(imported.platform, Platform::Ios);
    assert_eq!(imported.fingerprint, FINGERPRINT);
    assert_eq!(imported.bytecode_version, Some(99));
    let dir = store.update_dir(&id);
    assert_eq!(dir, store.root().join("updates").join(&id));
    for name in ["native.json", "bundle.hbc", asset_path("ios")] {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), std::fs::read(bundle.join(name)).unwrap(), "{name}");
    }
    let expected = update_manifest_json(&update_manifest(&native).unwrap());
    assert_eq!(std::fs::read_to_string(dir.join("manifest.json")).unwrap(), expected);
    let (verified, manifest) = store.verify_update(&id).unwrap();
    assert_eq!(verified, native);
    assert_eq!(manifest, expected);
    assert!(leftovers(&store).is_empty(), "{:?}", leftovers(&store));
}

#[test]
fn a_second_import_copies_nothing() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "android", Some(FINGERPRINT), "first", 99);
    let store = Store::open(&work.path().join("data"));
    let first = store.import(&bundle, PlainJs::Refuse).unwrap();
    let inode = std::fs::metadata(store.update_dir(&first.update_id).join("native.json")).unwrap().ino();
    let second = store.import(&bundle, PlainJs::Refuse).unwrap();
    assert!(!second.copied);
    assert_eq!(second.update_id, first.update_id);
    assert_eq!(std::fs::metadata(store.update_dir(&first.update_id).join("native.json")).unwrap().ino(), inode);
    assert_eq!(updates(&store), [first.update_id]);
    assert!(leftovers(&store).is_empty(), "{:?}", leftovers(&store));
}

#[test]
fn a_changed_file_is_ota_bundle_invalid() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    let asset = bundle.join(asset_path("ios"));
    let mut bytes = std::fs::read(&asset).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&asset, bytes).unwrap();
    let store = Store::open(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ota_bundle_invalid", "{error}");
    assert!(error.to_string().contains(asset_path("ios")), "{error}");
    assert!(updates(&store).is_empty());
}

#[test]
fn an_extra_file_is_ota_bundle_invalid() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    std::fs::write(bundle.join("extra.txt"), "x").unwrap();
    let store = Store::open(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ota_bundle_invalid", "{error}");
    assert!(error.to_string().contains("extra.txt"), "{error}");
    // A manifest.json beside the files of a bundle is an extra file too: only the store writes one.
    std::fs::remove_file(bundle.join("extra.txt")).unwrap();
    std::fs::write(bundle.join("manifest.json"), "{}").unwrap();
    assert_eq!(store.import(&bundle, PlainJs::Refuse).unwrap_err().code(), "ota_bundle_invalid");
    assert!(updates(&store).is_empty());
}

#[test]
fn a_bundle_with_no_fingerprint_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", None, "first", 99);
    let store = Store::open(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Allow).unwrap_err();
    assert!(matches!(error, OtaError::NoFingerprint { .. }), "{error:?}");
    assert_eq!(error.code(), "ota_no_fingerprint");
    assert!(updates(&store).is_empty());
}

#[test]
fn plain_js_is_refused_without_the_flag_and_taken_with_it() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    let native = plain_bundle(&bundle, "ios", Some(FINGERPRINT), "plain");
    let store = Store::open(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "plain_js_refused", "{error}");
    assert!(updates(&store).is_empty());
    let imported = store.import(&bundle, PlainJs::Allow).unwrap();
    assert_eq!(imported.update_id, update_id(&native).unwrap());
    assert_eq!(imported.bytecode_version, None);
    store.verify_update(&imported.update_id).unwrap();
}

#[test]
fn a_bundle_with_10_001_files_is_ota_limit() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    let mut native = hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "many", 99);
    let empty = FileEntry { bytes: 0, sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into() };
    std::fs::create_dir_all(bundle.join("assets/many")).unwrap();
    // With the launch file and the asset of `hbc_bundle`: MAX_FILES + 1 files.
    for i in 0..MAX_FILES - 1 {
        let path = format!("assets/many/f{i:05}.png");
        std::fs::write(bundle.join(&path), "").unwrap();
        native.files.insert(path, empty.clone());
    }
    assert_eq!(native.files.len(), MAX_FILES + 1);
    write_manifest(&bundle, &native);
    let store = Store::open(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ota_limit", "{error}");
    assert!(updates(&store).is_empty(), "{:?}", updates(&store));
}

#[test]
fn an_update_that_was_changed_in_the_store_does_not_verify() {
    let work = tempfile::tempdir().unwrap();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    let store = Store::open(&work.path().join("data"));
    let id = store.import(&bundle, PlainJs::Refuse).unwrap().update_id;
    let manifest = store.update_dir(&id).join("manifest.json");
    let mut bytes = std::fs::read(&manifest).unwrap();
    let last = bytes.len() - 2;
    bytes[last] ^= 0x01;
    std::fs::write(&manifest, &bytes).unwrap();
    let error = store.verify_update(&id).unwrap_err();
    assert_eq!(error.code(), "ota_store_invalid", "{error}");
    assert_eq!(std::fs::read(&manifest).unwrap(), bytes, "a read never repairs an update");
    // An import of the same id makes the update again from the bundle (review of Task 11).
    assert!(store.import(&bundle, PlainJs::Refuse).unwrap().copied);
    store.verify_update(&id).unwrap();
    assert_ne!(std::fs::read(&manifest).unwrap(), bytes);
    assert_eq!(updates(&store), [id]);
    assert!(leftovers(&store).is_empty(), "{:?}", leftovers(&store));
}

#[test]
fn the_same_files_under_two_fingerprints_are_two_updates() {
    let work = tempfile::tempdir().unwrap();
    let store = Store::open(&work.path().join("data"));
    let first = work.path().join("first");
    let second = work.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    hbc_bundle(&first, "ios", Some(FINGERPRINT), "same", 99);
    hbc_bundle(&second, "ios", Some(OTHER_FINGERPRINT), "same", 99);
    let a = store.import(&first, PlainJs::Refuse).unwrap();
    let b = store.import(&second, PlainJs::Refuse).unwrap();
    assert_ne!(a.update_id, b.update_id);
    assert!(a.copied && b.copied);
    let mut both = vec![a.update_id, b.update_id];
    both.sort();
    assert_eq!(updates(&store), both);
}
