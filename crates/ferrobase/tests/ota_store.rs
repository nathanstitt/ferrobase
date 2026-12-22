//! The update store (spec `docs/specs/2026-12-07-build-5c-ota-design.md`, section 8): its layout, the import of a
//! bundle and the verification of an update. Bundles are made by the test: no app, no binary, no compiler.
use crate::log_lines::{TestLog, test_log};
use crate::ota_support;

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use ferrobase::ota::{Channel, Index, MAX_CHANNELS, MAX_FILES, MAX_RELEASES, OtaError, PlainJs, Source, Store, rfc3339};
use ferrobase_build::{FileEntry, IosLinkSet, LinkedSet, Platform, update_id, update_manifest, update_manifest_json};
use ota_support::{asset_path, hbc_bundle, plain_bundle, write_manifest};

const FINGERPRINT: &str = "5e9a21c0075632d98638";
const OTHER_FINGERPRINT: &str = "0123456789abcdef0123";
const THIRD_FINGERPRINT: &str = "fedcba9876543210fedc";
/// 2026-12-07T09:30:00Z.
const NOW: u64 = 1_796_635_800;

/// The store of `data` with the record `"all"` for each iOS fingerprint of these tests: an iOS import needs the record
/// of its fingerprint (Task 13).
fn open_store(data: &Path) -> Store {
    let store = Store::open(data);
    for fingerprint in [FINGERPRINT, OTHER_FINGERPRINT, THIRD_FINGERPRINT] {
        store.register_ios_binary(fingerprint, &LinkedSet::All).unwrap();
    }
    store
}

/// A record of these groups and no framework.
fn groups(groups: &[&str]) -> LinkedSet {
    LinkedSet::Set(IosLinkSet::new(groups.iter().map(ToString::to_string), Vec::new()))
}

/// Writes an iOS bytecode bundle with the text `label` into `<work>/<label>` whose `iosLinkSet` has these groups.
fn ios_bundle(work: &Path, fingerprint: &str, label: &str, groups: &[&str]) -> std::path::PathBuf {
    let dir = work.join(label);
    std::fs::create_dir_all(&dir).unwrap();
    let mut native = hbc_bundle(&dir, "ios", Some(fingerprint), label, 99);
    native.ios_link_set = Some(IosLinkSet::new(groups.iter().map(ToString::to_string), Vec::new()));
    write_manifest(&dir, &native);
    dir
}

/// Writes a bytecode bundle with the text `label` into `<work>/<label>`, imports it, and gives its update id.
fn import(store: &Store, work: &Path, platform: &str, fingerprint: &str, label: &str) -> String {
    let dir = work.join(label);
    std::fs::create_dir_all(&dir).unwrap();
    hbc_bundle(&dir, platform, Some(fingerprint), label, 99);
    store.import(&dir, PlainJs::Refuse).unwrap().update_id
}

/// Imports a bundle as [`import`] does and releases it at [`NOW`]: a change sweeps each update with no release, so a
/// test imports a bundle just before its release.
fn import_and_release(
    store: &Store,
    work: &Path,
    channel: &Channel,
    platform: &str,
    fingerprint: &str,
    label: &str,
    source: Source,
) -> String {
    let id = import(store, work, platform, fingerprint, label);
    assert!(store.release(channel, &id, source, NOW).unwrap().changed);
    id
}

/// The update ids of the line, in the order of the list.
fn ids(index: &Index, channel: &str, platform: &str, fingerprint: &str) -> Vec<String> {
    index.channels[channel][platform][fingerprint].releases.iter().map(|r| r.update_id.clone()).collect()
}

fn production() -> Channel {
    Channel::production()
}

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
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    let native = hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    let store = open_store(&work.path().join("data"));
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
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "android", Some(FINGERPRINT), "first", 99);
    let store = open_store(&work.path().join("data"));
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
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    let asset = bundle.join(asset_path("ios"));
    let mut bytes = std::fs::read(&asset).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&asset, bytes).unwrap();
    let store = open_store(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ota_bundle_invalid", "{error}");
    assert!(error.to_string().contains(asset_path("ios")), "{error}");
    assert!(updates(&store).is_empty());
}

#[test]
fn an_extra_file_is_ota_bundle_invalid() {
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    std::fs::write(bundle.join("extra.txt"), "x").unwrap();
    let store = open_store(&work.path().join("data"));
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
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", None, "first", 99);
    let store = open_store(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Allow).unwrap_err();
    assert!(matches!(error, OtaError::NoFingerprint { .. }), "{error:?}");
    assert_eq!(error.code(), "ota_no_fingerprint");
    assert!(updates(&store).is_empty());
}

#[test]
fn plain_js_is_refused_without_the_flag_and_taken_with_it() {
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    let native = plain_bundle(&bundle, "ios", Some(FINGERPRINT), "plain");
    let store = open_store(&work.path().join("data"));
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
    let work = ferrobase_testlog::private_tempdir();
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
    let store = open_store(&work.path().join("data"));
    let error = store.import(&bundle, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ota_limit", "{error}");
    assert!(updates(&store).is_empty(), "{:?}", updates(&store));
}

#[test]
fn an_update_that_was_changed_in_the_store_does_not_verify() {
    let work = ferrobase_testlog::private_tempdir();
    let bundle = bundle_dir(work.path());
    hbc_bundle(&bundle, "ios", Some(FINGERPRINT), "first", 99);
    let store = open_store(&work.path().join("data"));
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
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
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

#[test]
fn a_release_adds_to_the_list_and_is_current() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let empty = Store::open(&work.path().join("empty"));
    assert_eq!(
        empty.read_index().unwrap(),
        Index { format_version: 1, generation: 0, nonce: String::new(), channels: Default::default() },
        "no file: the empty index"
    );
    assert_eq!(empty.generation().unwrap(), ferrobase::ota::Generation::default());
    let first = import(&store, work.path(), "ios", FINGERPRINT, "first");
    let released = store.release(&production(), &first, Source::Serve, NOW).unwrap();
    assert_eq!(released.channel, "production");
    assert_eq!(released.platform, Platform::Ios);
    assert_eq!(released.fingerprint, FINGERPRINT);
    assert_eq!(released.current, first);
    assert!(released.changed);
    let second = import(&store, work.path(), "ios", FINGERPRINT, "second");
    let released = store.release(&production(), &second, Source::Publish, NOW + 60).unwrap();
    assert_eq!(released.current, second);
    assert!(released.changed);
    let index = store.read_index().unwrap();
    assert_eq!(ids(&index, "production", "ios", FINGERPRINT), [first.clone(), second.clone()]);
    let line = &index.channels["production"]["ios"][FINGERPRINT];
    assert!(line.active);
    assert_eq!(line.current, second);
    assert_eq!(line.releases[0].source, Source::Serve);
    assert_eq!(line.releases[1].source, Source::Publish);
    assert_eq!(line.releases[1].released_at, rfc3339(NOW + 60));
    // An id that the store does not hold, or that is no update id.
    for id in ["0123456789abcdef0123456789abcdef", "../x"] {
        let error = store.release(&production(), id, Source::Publish, NOW).unwrap_err();
        assert_eq!(error.code(), "ota_unknown_update", "{error}");
    }
}

#[test]
fn index_json_has_the_form_of_the_spec() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let dir = work.path().join("first");
    std::fs::create_dir_all(&dir).unwrap();
    let native = hbc_bundle(&dir, "ios", Some(FINGERPRINT), "first", 99);
    let id = store.import(&dir, PlainJs::Refuse).unwrap().update_id;
    store.release(&production(), &id, Source::Serve, NOW).unwrap();
    let bundle_id = native.bundle_id;
    // The random nonce of the last commit (review of Task 15, item 1).
    let nonce = store.generation().unwrap().nonce;
    // Three records of `open_store` and one release: four changes.
    let expected = format!(
        r#"{{
    "formatVersion": 1,
    "generation": 4,
    "nonce": "{nonce}",
    "channels": {{
        "production": {{
            "ios": {{
                "5e9a21c0075632d98638": {{
                    "active": true,
                    "current": "{id}",
                    "releases": [
                        {{
                            "updateId": "{id}",
                            "bundleId": "{bundle_id}",
                            "releasedAt": "2026-12-07T09:30:00Z",
                            "source": "serve"
                        }}
                    ]
                }}
            }}
        }}
    }}
}}
"#
    );
    assert_eq!(std::fs::read_to_string(store.root().join("index.json")).unwrap(), expected);
}

#[test]
fn the_11th_release_removes_the_oldest_that_is_not_current_and_its_directory() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let all: Vec<String> = (0..=MAX_RELEASES)
        .map(|n| import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, &format!("r{n}"), Source::Publish))
        .collect();
    let index = store.read_index().unwrap();
    assert_eq!(ids(&index, "production", "android", FINGERPRINT), all[1..]);
    assert_eq!(index.channels["production"]["android"][FINGERPRINT].current, all[MAX_RELEASES]);
    let mut kept = all[1..].to_vec();
    kept.sort();
    assert_eq!(updates(&store), kept, "the first update and its directory are gone");
    for id in &all[1..] {
        store.verify_update(id).unwrap();
    }
}

/// A release always makes its update current, so the rule "the oldest that is not current" protects the current
/// release of the line before the change only while it stays current: a publish of the oldest release of a full list
/// keeps the list; the next release makes its own update current and removes the oldest.
#[test]
fn the_current_release_is_never_removed() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let full: Vec<String> = (0..MAX_RELEASES)
        .map(|n| import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, &format!("r{n}"), Source::Publish))
        .collect();
    let released = store.release(&production(), &full[0], Source::Publish, NOW + 100).unwrap();
    assert!(released.changed);
    assert_eq!(released.current, full[0]);
    let index = store.read_index().unwrap();
    assert_eq!(ids(&index, "production", "ios", FINGERPRINT), full, "the full list stays");
    assert_eq!(index.channels["production"]["ios"][FINGERPRINT].current, full[0]);
    store.verify_update(&full[0]).unwrap();
    for n in 0..MAX_RELEASES {
        let id = &import(&store, work.path(), "ios", FINGERPRINT, &format!("more{n}"));
        let released = store.release(&production(), id, Source::Publish, NOW + 200).unwrap();
        let index = store.read_index().unwrap();
        let line = &index.channels["production"]["ios"][FINGERPRINT];
        assert_eq!(line.current, *id);
        assert_eq!(released.current, *id);
        assert_eq!(line.releases.len(), MAX_RELEASES);
        assert_eq!(line.releases.last().unwrap().update_id, *id, "the current release is in the list");
        store.verify_update(id).unwrap();
    }
}

#[test]
fn a_publish_of_a_listed_update_only_moves_current() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let first = import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "first", Source::Serve);
    let second = import(&store, work.path(), "ios", FINGERPRINT, "second");
    store.release(&production(), &second, Source::Serve, NOW + 1).unwrap();
    let before = store.read_index().unwrap();
    let released = store.release(&production(), &first, Source::Publish, NOW + 2).unwrap();
    assert!(released.changed);
    assert_eq!(released.current, first);
    let after = store.read_index().unwrap();
    let mut expected = before.clone();
    expected.generation += 1;
    assert_ne!(after.nonce, before.nonce, "a change writes a new nonce");
    expected.nonce.clone_from(&after.nonce);
    expected.channels.get_mut("production").unwrap().get_mut("ios").unwrap().get_mut(FINGERPRINT).unwrap().current = first.clone();
    assert_eq!(after, expected, "the list, its times and its sources stay; only current moves");
    // A publish of the current update of an active line changes nothing.
    let inode = std::fs::metadata(store.root().join("index.json")).unwrap().ino();
    let released = store.release(&production(), &first, Source::Publish, NOW + 3).unwrap();
    assert!(!released.changed);
    assert_eq!(std::fs::metadata(store.root().join("index.json")).unwrap().ino(), inode);
}

#[test]
fn a_serve_release_of_a_listed_update_changes_nothing() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let first = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "first", Source::Serve);
    let second = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "second", Source::Serve);
    // The operator rolls back to the first release; then the server starts again and builds the second.
    store.release(&production(), &first, Source::Publish, NOW + 2).unwrap();
    let path = store.root().join("index.json");
    let bytes = std::fs::read(&path).unwrap();
    let inode = std::fs::metadata(&path).unwrap().ino();
    let released = store.release(&production(), &second, Source::Serve, NOW + 3).unwrap();
    assert!(!released.changed);
    assert_eq!(released.current, first, "a serve release never undoes the operator");
    assert_eq!(released.platform, Platform::Android);
    assert_eq!(released.fingerprint, FINGERPRINT);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
}

/// A new line of `publish` sets the other lines of its channel and platform inactive (review of Task 15, item 2: no
/// longer a `serve` release), and a publish to an old fingerprint sets its line active again.
#[test]
fn a_new_fingerprint_of_publish_sets_the_others_inactive_and_a_publish_sets_one_active_again() {
    const THIRD: &str = "fedcba9876543210fedc";
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let old = import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "old", Source::Serve);
    let other = import_and_release(&store, work.path(), &production(), "ios", OTHER_FINGERPRINT, "other", Source::Serve);
    import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "android", Source::Serve);
    import_and_release(&store, work.path(), &"staging".parse().unwrap(), "ios", FINGERPRINT, "staging", Source::Serve);
    let active = |index: &Index, channel: &str, platform: &str, fingerprint: &str| index.channels[channel][platform][fingerprint].active;
    let index = store.read_index().unwrap();
    assert!(active(&index, "production", "ios", FINGERPRINT) && active(&index, "production", "ios", OTHER_FINGERPRINT));

    // A publish for a new fingerprint: the other iOS lines of the channel are inactive, and nothing else.
    let new = import(&store, work.path(), "ios", THIRD, "new");
    assert!(store.release(&production(), &new, Source::Publish, NOW + 1).unwrap().changed);
    let index = store.read_index().unwrap();
    assert!(active(&index, "production", "ios", THIRD));
    assert!(!active(&index, "production", "ios", FINGERPRINT));
    assert!(!active(&index, "production", "ios", OTHER_FINGERPRINT));
    assert!(active(&index, "production", "android", FINGERPRINT), "another platform");
    assert!(active(&index, "staging", "ios", FINGERPRINT), "another channel");

    // A publish for an old fingerprint sets its line active and changes no other line.
    let fix = import(&store, work.path(), "ios", FINGERPRINT, "fix");
    let released = store.release(&production(), &fix, Source::Publish, NOW + 2).unwrap();
    assert!(released.changed);
    let index = store.read_index().unwrap();
    assert!(active(&index, "production", "ios", FINGERPRINT));
    assert!(active(&index, "production", "ios", THIRD));
    assert!(!active(&index, "production", "ios", OTHER_FINGERPRINT));
    assert_eq!(ids(&index, "production", "ios", FINGERPRINT), [old, fix.clone()]);

    // A publish of the current update of an inactive line sets it active.
    let released = store.release(&production(), &other, Source::Publish, NOW + 3).unwrap();
    assert!(released.changed);
    assert!(active(&store.read_index().unwrap(), "production", "ios", OTHER_FINGERPRINT));
}

#[test]
fn channel_17_is_ota_limit() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let id = import(&store, work.path(), "ios", FINGERPRINT, "one");
    for n in 0..MAX_CHANNELS {
        let channel: Channel = format!("c{n}").parse().unwrap();
        store.release(&channel, &id, Source::Publish, NOW).unwrap();
    }
    let before = std::fs::read(store.root().join("index.json")).unwrap();
    let error = store.release(&"c16".parse().unwrap(), &id, Source::Publish, NOW).unwrap_err();
    assert_eq!(error.code(), "ota_limit", "{error}");
    assert!(error.to_string().contains("16"), "{error}");
    assert_eq!(std::fs::read(store.root().join("index.json")).unwrap(), before);
    // A channel that exists takes more releases.
    let other = import(&store, work.path(), "ios", FINGERPRINT, "two");
    store.release(&"c15".parse().unwrap(), &other, Source::Publish, NOW).unwrap();
}

#[test]
fn a_channel_name_follows_the_pattern() {
    for good in ["production", "a", "a-1", &"a".repeat(32)] {
        let channel: Channel = good.parse().unwrap_or_else(|e| panic!("{good}: {e}"));
        assert_eq!(channel.as_str(), good);
    }
    for bad in ["A", "1a", "-a", &"a".repeat(33), "", "a_b"] {
        let error = bad.parse::<Channel>().unwrap_err();
        assert!(error.contains("[a-z][a-z0-9-]{0,31}"), "{bad:?}: {error}");
    }
    assert_eq!(Channel::production().as_str(), "production");
}

#[test]
fn an_update_with_no_release_is_swept_by_the_next_change() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let x = import(&store, work.path(), "ios", FINGERPRINT, "x");
    let y = import(&store, work.path(), "ios", FINGERPRINT, "y");
    // What a stopped change leaves.
    std::fs::create_dir(store.root().join("tmp-0123456789abcdef")).unwrap();
    std::fs::write(store.root().join("index.json.tmp-0123456789abcdef"), "{").unwrap();
    store.release(&production(), &y, Source::Serve, NOW).unwrap();
    assert_eq!(updates(&store), [y]);
    let mut root: Vec<String> =
        std::fs::read_dir(store.root()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    root.sort();
    assert_eq!(root, ["binaries", "generation", "index.json", "lock", "updates"]);
    assert_eq!(store.verify_update(&x).unwrap_err().code(), "ota_unknown_update");
}

#[test]
fn an_index_that_does_not_parse_is_ota_store_invalid() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let id = import(&store, work.path(), "ios", FINGERPRINT, "one");
    store.release(&production(), &id, Source::Serve, NOW).unwrap();
    let path = store.root().join("index.json");
    let good = std::fs::read_to_string(&path).unwrap();
    let line = format!(r#""{FINGERPRINT}": {{"#);
    let other_line = format!(r#""{OTHER_FINGERPRINT}": {{"active": true, "current": "{id}", "releases": []}}, "{FINGERPRINT}": {{"#);
    let bad = [
        ("not JSON", "{".to_string()),
        ("an unknown key", good.replacen(r#""formatVersion": 1,"#, r#""formatVersion": 1, "extra": 0,"#, 1)),
        ("a duplicate key", good.replacen(r#""active": true,"#, r#""active": false, "active": true,"#, 1)),
        ("a duplicate channel", good.replacen(r#""production": {"#, r#""production": {}, "production": {"#, 1)),
        ("a bad channel", good.replacen(r#""production": {"#, r#""Production": {"#, 1)),
        ("a bad platform", good.replacen(r#""ios": {"#, r#""web": {"#, 1)),
        ("a bad fingerprint", good.replacen(&line, r#""5E9A21C0075632D98638": {"#, 1)),
        ("a bad update id", good.replace(&id, "../x")),
        ("current not in the list", good.replacen(&format!(r#""current": "{id}""#), r#""current": "0123456789abcdef0123456789abcdef""#, 1)),
        ("an empty list", good.replacen(&line, &other_line, 1)),
    ];
    for (what, text) in bad {
        assert_ne!(text, good, "{what}: the test changed nothing");
        std::fs::write(&path, &text).unwrap();
        let error = store.read_index().unwrap_err();
        assert_eq!(error.code(), "ota_store_invalid", "{what}: {error}");
        assert!(error.to_string().contains("index.json"), "{what}: {error}");
        // A change refuses the store too, and never repairs it.
        assert_eq!(store.release(&production(), &id, Source::Publish, NOW).unwrap_err().code(), "ota_store_invalid", "{what}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{what}");
    }
}

/// Review of Task 12, finding 2: each release of the index names an update of the store that is filed under its own
/// platform and fingerprint, with its own bundle id, and `releasedAt` and `bundleId` have their strict forms.
#[test]
fn an_index_that_names_a_missing_or_misfiled_update_is_ota_store_invalid() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let id = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "one", Source::Serve);
    let path = store.root().join("index.json");
    let good = std::fs::read_to_string(&path).unwrap();
    let bundle_id = store.read_index().unwrap().channels["production"]["android"][FINGERPRINT].releases[0].bundle_id.clone();
    let bad = [
        ("another fingerprint", good.replace(FINGERPRINT, OTHER_FINGERPRINT)),
        ("another platform", good.replace("\"android\"", "\"ios\"")),
        ("another bundle id", good.replace(&bundle_id, "0123456789abcdef0123")),
        ("a bundle id of another form", good.replace(&bundle_id, "0123456789ABCDEF0123")),
        ("a short bundle id", good.replace(&bundle_id, "0123")),
        ("a time with a space", good.replace("2026-12-07T09:30:00Z", "2026-12-07 09:30:00Z")),
        ("a time with no zone", good.replace("2026-12-07T09:30:00Z", "2026-12-07T09:30:00")),
        ("a day that does not exist", good.replace("2026-12-07T09:30:00Z", "2026-02-30T09:30:00Z")),
        ("an hour that does not exist", good.replace("2026-12-07T09:30:00Z", "2026-12-07T24:30:00Z")),
        ("fractions of a second", good.replace("2026-12-07T09:30:00Z", "2026-12-07T09:30:00.5Z")),
    ];
    for (what, text) in bad {
        assert_ne!(text, good, "{what}: the test changed nothing");
        std::fs::write(&path, &text).unwrap();
        let error = store.read_index().unwrap_err();
        assert_eq!(error.code(), "ota_store_invalid", "{what}: {error}");
    }
    std::fs::write(&path, &good).unwrap();
    store.read_index().unwrap();
    // An update that the index names and the store does not hold.
    std::fs::remove_dir_all(store.update_dir(&id)).unwrap();
    let error = store.read_index().unwrap_err();
    assert_eq!(error.code(), "ota_store_invalid", "{error}");
    assert!(error.to_string().contains(&id), "{error}");
}

/// Final review, S4: an index put back from a backup can name an update that a sweep deleted. Such a release is a
/// damaged release: `status` shows it, and a publish or a serve release to its line still works and replaces it. A
/// missing update of another line does not stop a release, and stays as it is.
#[test]
fn a_release_whose_update_directory_is_missing_is_replaced_by_the_next_release_of_its_line() {
    for source in [Source::Publish, Source::Serve] {
        let work = ferrobase_testlog::private_tempdir();
        let store = open_store(&work.path().join("data"));
        let beta: Channel = "beta".parse().unwrap();
        let a = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "a", Source::Publish);
        let swept = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "b", Source::Publish);
        let other = import_and_release(&store, work.path(), &beta, "android", FINGERPRINT, "o", Source::Publish);
        std::fs::remove_dir_all(store.update_dir(&swept)).unwrap();
        std::fs::remove_dir_all(store.update_dir(&other)).unwrap();
        let (_, damaged) = store.status().unwrap();
        let mut named: Vec<(&str, &str)> = damaged.iter().map(|d| (d.channel.as_str(), d.update_id.as_str())).collect();
        named.sort();
        assert_eq!(named, [("beta", other.as_str()), ("production", swept.as_str())], "{source:?}");
        // A release of an update that is in the list: the missing current release goes, and the release is current.
        let released = store.release(&production(), &a, source, NOW).unwrap();
        assert!(released.changed, "{source:?}");
        assert_eq!(released.current, a, "{source:?}");
        let (index, _) = store.status().unwrap();
        assert_eq!(ids(&index, "production", "android", FINGERPRINT), std::slice::from_ref(&a), "{source:?}");
        assert_eq!(ids(&index, "beta", "android", FINGERPRINT), std::slice::from_ref(&other), "the other line is not changed: {source:?}");
        // A new update to the line.
        let c = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "c", source);
        let (index, _) = store.status().unwrap();
        assert_eq!(ids(&index, "production", "android", FINGERPRINT), [a.clone(), c.clone()], "{source:?}");
        assert_eq!(index.channels["production"]["android"][FINGERPRINT].current, c, "{source:?}");
        let (_, damaged) = store.status().unwrap();
        assert_eq!(damaged.len(), 1, "{damaged:?}");
        assert_eq!(damaged[0].update_id, other, "{source:?}");
    }
}

/// Final review, S4: a damage of another kind (a `native.json` of another update) still stops a publish, as before.
#[test]
fn a_misfiled_update_still_stops_a_release() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let a = import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "a", Source::Publish);
    std::fs::write(store.update_dir(&a).join("native.json"), "{").unwrap();
    let b = import(&store, work.path(), "android", FINGERPRINT, "b");
    assert_eq!(store.release(&production(), &b, Source::Publish, NOW).unwrap_err().code(), "ota_store_invalid");
}

#[test]
fn an_index_of_format_2_is_ota_store_invalid() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    std::fs::create_dir_all(store.root()).unwrap();
    std::fs::write(
        store.root().join("index.json"),
        r#"{"formatVersion": 2, "generation": 1, "nonce": "0123456789abcdef", "channels": {}}"#,
    )
    .unwrap();
    let error = store.read_index().unwrap_err();
    assert_eq!(error.code(), "ota_store_invalid", "{error}");
    assert!(error.to_string().contains("formatVersion"), "{error}");
    std::fs::write(
        store.root().join("index.json"),
        r#"{"formatVersion": 1, "generation": 7, "nonce": "0123456789abcdef", "channels": {}}"#,
    )
    .unwrap();
    assert_eq!(
        store.read_index().unwrap(),
        Index { format_version: 1, generation: 7, nonce: "0123456789abcdef".into(), channels: Default::default() }
    );
    // The generation and its nonce are part of the format.
    std::fs::write(store.root().join("index.json"), r#"{"formatVersion": 1, "nonce": "0123456789abcdef", "channels": {}}"#).unwrap();
    assert_eq!(store.read_index().unwrap_err().code(), "ota_store_invalid");
    std::fs::write(store.root().join("index.json"), r#"{"formatVersion": 1, "generation": 7, "channels": {}}"#).unwrap();
    assert_eq!(store.read_index().unwrap_err().code(), "ota_store_invalid");
    std::fs::write(store.root().join("index.json"), r#"{"formatVersion": 1, "generation": 7, "nonce": "XYZ", "channels": {}}"#).unwrap();
    assert_eq!(store.read_index().unwrap_err().code(), "ota_store_invalid");
}

#[test]
fn rfc3339_gives_the_date() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(rfc3339(1_796_635_800), "2026-12-07T09:30:00Z");
    assert_eq!(rfc3339(951_782_400 + 86_400 - 1), "2000-02-29T23:59:59Z");
    assert_eq!(rfc3339(4_107_542_400), "2100-03-01T00:00:00Z");
}

/// Three releases a, b, c of one Android line of `production`.
fn three_releases(store: &Store, work: &Path) -> [String; 3] {
    ["a", "b", "c"].map(|label| import_and_release(store, work, &production(), "android", FINGERPRINT, label, Source::Publish))
}

#[test]
fn rollback_takes_the_release_before_current() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let [a, b, c] = three_releases(&store, work.path());
    let released = store.rollback(&production(), Platform::Android, None, None).unwrap();
    assert_eq!(released.current, b);
    assert!(released.changed);
    assert_eq!(
        (released.channel.as_str(), released.platform, released.fingerprint.as_str()),
        ("production", Platform::Android, FINGERPRINT)
    );
    assert_eq!(store.rollback(&production(), Platform::Android, Some(FINGERPRINT), None).unwrap().current, a);
    let index = store.read_index().unwrap();
    assert_eq!(index.channels["production"]["android"][FINGERPRINT].current, a);
    assert_eq!(ids(&index, "production", "android", FINGERPRINT), [a, b, c.clone()], "a rollback moves only current");
    // The updates stay in the store: each is in the list.
    store.verify_update(&c).unwrap();
}

#[test]
fn rollback_to_names_a_release() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let [a, _, c] = three_releases(&store, work.path());
    assert_eq!(store.rollback(&production(), Platform::Android, None, Some(&a)).unwrap().current, a);
    // `--to` also moves forward again.
    let released = store.rollback(&production(), Platform::Android, None, Some(&c)).unwrap();
    assert_eq!(released.current, c);
    assert!(released.changed);
    // To the current release: no change, and no write.
    let inode = std::fs::metadata(store.root().join("index.json")).unwrap().ino();
    assert!(!store.rollback(&production(), Platform::Android, None, Some(&c)).unwrap().changed);
    assert_eq!(std::fs::metadata(store.root().join("index.json")).unwrap().ino(), inode);
}

#[test]
fn rollback_with_no_earlier_release_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    // No line at all.
    let error = store.rollback(&production(), Platform::Android, None, None).unwrap_err();
    assert_eq!(error.code(), "no_earlier_release", "{error}");
    assert!(error.to_string().contains("no release for android"), "{error}");
    // A fingerprint that has no line is named (review of Task 13, finding 4).
    let error = store.rollback(&production(), Platform::Android, Some(FINGERPRINT), None).unwrap_err();
    assert_eq!(error.code(), "ota_unknown_line", "{error}");
    import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "only", Source::Publish);
    let before = std::fs::read(store.root().join("index.json")).unwrap();
    let error = store.rollback(&production(), Platform::Android, None, None).unwrap_err();
    assert!(matches!(error, OtaError::NoEarlierRelease { .. }), "{error:?}");
    assert_eq!(std::fs::read(store.root().join("index.json")).unwrap(), before);
    // Another channel has no line.
    let staging: Channel = "staging".parse().unwrap();
    assert_eq!(store.rollback(&staging, Platform::Android, None, None).unwrap_err().code(), "no_earlier_release");
}

#[test]
fn rollback_to_an_unknown_update_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    three_releases(&store, work.path());
    // A serve release: a new line of a publish would retire the line of FINGERPRINT (review of Task 15, item 2).
    let other = import_and_release(&store, work.path(), &production(), "android", OTHER_FINGERPRINT, "other", Source::Serve);
    let before = std::fs::read(store.root().join("index.json")).unwrap();
    for to in ["0123456789abcdef0123456789abcdef", other.as_str(), "../x"] {
        let error = store.rollback(&production(), Platform::Android, Some(FINGERPRINT), Some(to)).unwrap_err();
        assert_eq!(error.code(), "ota_unknown_update", "{to}: {error}");
    }
    assert_eq!(std::fs::read(store.root().join("index.json")).unwrap(), before);
}

#[test]
fn rollback_needs_a_fingerprint_when_two_are_active() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let [_, b, _] = three_releases(&store, work.path());
    // Serve releases: a new line of a publish would retire the line of FINGERPRINT (review of Task 15, item 2).
    import_and_release(&store, work.path(), &production(), "android", OTHER_FINGERPRINT, "o1", Source::Serve);
    import_and_release(&store, work.path(), &production(), "android", OTHER_FINGERPRINT, "o2", Source::Serve);
    let error = store.rollback(&production(), Platform::Android, None, None).unwrap_err();
    assert!(matches!(error, OtaError::AmbiguousFingerprint { .. }), "{error:?}");
    assert_eq!(error.code(), "ota_ambiguous_fingerprint");
    for fingerprint in [FINGERPRINT, OTHER_FINGERPRINT] {
        assert!(error.to_string().contains(fingerprint), "{error}");
    }
    assert_eq!(store.rollback(&production(), Platform::Android, Some(FINGERPRINT), None).unwrap().current, b);
    // One active line again: no fingerprint is needed.
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    let released = store.rollback(&production(), Platform::Android, None, None).unwrap();
    assert_eq!(released.fingerprint, OTHER_FINGERPRINT);
}

#[test]
fn retire_sets_active_false() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let [_, _, c] = three_releases(&store, work.path());
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    let index = store.read_index().unwrap();
    let line = &index.channels["production"]["android"][FINGERPRINT];
    assert!(!line.active);
    assert_eq!(line.current, c, "a retire keeps the releases");
    // A second retire changes nothing; a line that does not exist is named.
    let inode = std::fs::metadata(store.root().join("index.json")).unwrap().ino();
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    assert_eq!(std::fs::metadata(store.root().join("index.json")).unwrap().ino(), inode);
    let error = store.retire(&production(), Platform::Ios, FINGERPRINT).unwrap_err();
    assert_eq!(error.code(), "ota_unknown_line", "{error}");
    assert!(error.to_string().contains(FINGERPRINT), "{error}");
    // A publish sets the line active again.
    import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "d", Source::Publish);
    assert!(store.read_index().unwrap().channels["production"]["android"][FINGERPRINT].active);
}

#[test]
fn import_and_release_imports_and_releases_in_one_change() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let dir = work.path().join("one");
    std::fs::create_dir_all(&dir).unwrap();
    let native = hbc_bundle(&dir, "ios", Some(FINGERPRINT), "one", 99);
    let (imported, released) = store.import_and_release(&dir, PlainJs::Refuse, &production(), Source::Publish, NOW).unwrap();
    assert_eq!(imported.update_id, update_id(&native).unwrap());
    assert!(imported.copied);
    assert_eq!(released.current, imported.update_id);
    assert!(released.changed);
    assert_eq!(updates(&store), std::slice::from_ref(&imported.update_id));
    // Again: nothing copied, nothing changed.
    let (again, released) = store.import_and_release(&dir, PlainJs::Refuse, &production(), Source::Serve, NOW).unwrap();
    assert!(!again.copied && !released.changed);
    // A bundle that does not import releases nothing.
    let bad = work.path().join("bad");
    std::fs::create_dir_all(&bad).unwrap();
    hbc_bundle(&bad, "ios", None, "bad", 99);
    let before = std::fs::read(store.root().join("index.json")).unwrap();
    assert_eq!(
        store.import_and_release(&bad, PlainJs::Refuse, &production(), Source::Publish, NOW).unwrap_err().code(),
        "ota_no_fingerprint"
    );
    assert_eq!(std::fs::read(store.root().join("index.json")).unwrap(), before);
}

#[test]
fn a_publish_of_a_bundle_that_uses_media_to_a_maps_record_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    let media = ios_bundle(work.path(), FINGERPRINT, "media", &["media"]);
    let error = store.import(&media, PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ios_group_not_linked", "{error}");
    assert!(error.to_string().contains("media") && error.to_string().contains("maps"), "{error}");
    assert!(updates(&store).is_empty() && leftovers(&store).is_empty());
    // A bundle of the record's set, or of less, is taken.
    store.import(&ios_bundle(work.path(), FINGERPRINT, "maps", &["maps"]), PlainJs::Refuse).unwrap();
    store.import(&ios_bundle(work.path(), FINGERPRINT, "none", &[]), PlainJs::Refuse).unwrap();
    // An iOS bundle with no link set is not a bundle of this build.
    let dir = work.path().join("no-set");
    std::fs::create_dir_all(&dir).unwrap();
    let mut native = hbc_bundle(&dir, "ios", Some(FINGERPRINT), "no-set", 99);
    native.ios_link_set = None;
    write_manifest(&dir, &native);
    assert_eq!(store.import(&dir, PlainJs::Refuse).unwrap_err().code(), "ota_bundle_invalid");
}

#[test]
fn a_record_of_all_takes_any_bundle() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(FINGERPRINT, &LinkedSet::All).unwrap();
    store.import(&ios_bundle(work.path(), FINGERPRINT, "many", &["maps", "media", "web"]), PlainJs::Refuse).unwrap();
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), Some(LinkedSet::All));
}

#[test]
fn an_ios_fingerprint_with_no_record_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), None);
    let error = store.import(&ios_bundle(work.path(), FINGERPRINT, "one", &[]), PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ios_link_set_missing", "{error}");
    assert!(error.to_string().contains("ferrobase ota register") && error.to_string().contains(FINGERPRINT), "{error}");
    assert!(updates(&store).is_empty());
    // Android has no record.
    let dir = work.path().join("android");
    std::fs::create_dir_all(&dir).unwrap();
    hbc_bundle(&dir, "android", Some(FINGERPRINT), "android", 99);
    store.import(&dir, PlainJs::Refuse).unwrap();
}

#[test]
fn a_second_record_of_one_fingerprint_is_refused_unless_equal() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    let path = store.root().join(format!("binaries/ios/{FINGERPRINT}.json"));
    let inode = std::fs::metadata(&path).unwrap().ino();
    store.register_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode, "the same record is no change");
    for other in [groups(&["maps", "media"]), LinkedSet::All] {
        let error = store.register_ios_binary(FINGERPRINT, &other).unwrap_err();
        assert_eq!(error.code(), "ios_link_set_invalid", "{error}");
    }
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), Some(groups(&["maps"])));
    for bad in ["5E9A21C0075632D98638", "short", "../../../../x0123456789"] {
        assert_eq!(store.register_ios_binary(bad, &LinkedSet::All).unwrap_err().code(), "ota_bundle_invalid", "{bad}");
    }
    assert!(leftovers(&store).is_empty(), "{:?}", leftovers(&store));
}

/// Review of Task 14, item 3: a record that a live iOS release needs a group of cannot be replaced; the refusal names
/// each such release. After the operator retires the line, the replace is done.
#[test]
fn a_replace_that_a_live_release_does_not_fit_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    let dir = ios_bundle(work.path(), FINGERPRINT, "maps", &["maps"]);
    let (imported, _) = store.import_and_release(&dir, PlainJs::Refuse, &production(), Source::Publish, NOW).unwrap();
    let staging: Channel = "staging".parse().unwrap();
    store.release(&staging, &imported.update_id, Source::Publish, NOW).unwrap();
    let generation = store.generation().unwrap();
    let error = store.replace_ios_binary(FINGERPRINT, &groups(&[])).unwrap_err();
    assert_eq!(error.code(), "ota_record_conflict", "{error}");
    let text = error.to_string();
    assert!(text.contains(&imported.update_id) && text.contains("production") && text.contains("staging"), "{text}");
    assert!(text.contains("maps"), "{text}");
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), Some(groups(&["maps"])), "the record stays");
    assert_eq!(store.generation().unwrap(), generation, "nothing changed");
    // A record that the release fits is no conflict; then the lines are retired, and any record is taken.
    store.replace_ios_binary(FINGERPRINT, &groups(&["maps", "media"])).unwrap();
    store.retire(&production(), Platform::Ios, FINGERPRINT).unwrap();
    assert_eq!(store.replace_ios_binary(FINGERPRINT, &groups(&[])).unwrap_err().code(), "ota_record_conflict", "staging is live");
    store.retire(&staging, Platform::Ios, FINGERPRINT).unwrap();
    store.replace_ios_binary(FINGERPRINT, &groups(&[])).unwrap();
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), Some(groups(&[])));
}

#[test]
fn a_record_that_does_not_read_is_ios_link_set_invalid() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    let dir = store.root().join("binaries/ios");
    std::fs::create_dir_all(&dir).unwrap();
    for text in ["{", "\"some\"", "{\"groups\": [\"maps\"]}", "{\"groups\": [], \"frameworks\": [], \"x\": 1}"] {
        std::fs::write(dir.join(format!("{FINGERPRINT}.json")), text).unwrap();
        let error = store.ios_binary(FINGERPRINT).unwrap_err();
        assert_eq!(error.code(), "ios_link_set_invalid", "{text}: {error}");
        let error = store.import(&ios_bundle(work.path(), FINGERPRINT, "one", &[]), PlainJs::Refuse).unwrap_err();
        assert_eq!(error.code(), "ios_link_set_invalid", "{text}: {error}");
    }
}

#[test]
fn a_debug_and_a_release_binary_register_two_records() {
    let fixture = ferrobase_build::fixture_lock::native_fixture();
    let version = ferrobase_build::BYTECODE_VERSION;
    let release = ferrobase_build::fingerprint(&fixture, Platform::Ios, version).unwrap().value;
    let debug = ferrobase_build::debug_fingerprint(&fixture, Platform::Ios, version).unwrap().value;
    assert_ne!(release, debug);
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(&release, &groups(&["maps"])).unwrap();
    store.register_ios_binary(&debug, &LinkedSet::All).unwrap();
    assert_eq!(store.ios_binary(&release).unwrap(), Some(groups(&["maps"])));
    assert_eq!(store.ios_binary(&debug).unwrap(), Some(LinkedSet::All));
    store.import(&ios_bundle(work.path(), &release, "release", &["maps"]), PlainJs::Refuse).unwrap();
    let error = store.import(&ios_bundle(work.path(), &release, "more", &["maps", "media"]), PlainJs::Refuse).unwrap_err();
    assert_eq!(error.code(), "ios_group_not_linked", "{error}");
    store.import(&ios_bundle(work.path(), &debug, "debug", &["maps", "media"]), PlainJs::Refuse).unwrap();
}

/// The ruling of Task 14: each change of the store bumps its generation under the lock, in `index.json` and in the
/// file `generation` that a server reads for each request; a call that changes nothing keeps it.
#[test]
fn each_change_bumps_the_generation() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    let generation = |expected: u64| {
        let index = store.read_index().unwrap();
        assert_eq!(store.generation().unwrap().number, expected);
        assert_eq!(index.generation, expected);
        assert_eq!(std::fs::read_to_string(store.root().join("generation")).unwrap(), format!("{expected} {}\n", index.nonce));
    };
    store.register_ios_binary(FINGERPRINT, &LinkedSet::All).unwrap();
    generation(1);
    // Final review, S7: the same record again is a change too (it commits a register that stopped before its commit).
    store.register_ios_binary(FINGERPRINT, &LinkedSet::All).unwrap();
    generation(2);
    let [a, b, _] = three_releases(&store, work.path());
    generation(5);
    // A serve release of a listed update and a rollback to the current one change nothing.
    store.release(&production(), &b, Source::Serve, NOW).unwrap();
    let current = store.read_index().unwrap().channels["production"]["android"][FINGERPRINT].current.clone();
    store.rollback(&production(), Platform::Android, None, Some(&current)).unwrap();
    generation(5);
    store.rollback(&production(), Platform::Android, None, Some(&a)).unwrap();
    generation(6);
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    generation(7);
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    generation(7);
    // An import alone changes no release.
    import(&store, work.path(), "android", FINGERPRINT, "d");
    generation(7);
}

/// A change that stopped after the rename of the index, before the generation file was written, leaves the file
/// behind: the next call under the lock writes it again, also when it changes nothing else.
#[test]
fn a_call_under_the_lock_repairs_a_stale_generation_file() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    let [a, ..] = three_releases(&store, work.path());
    assert_eq!(store.generation().unwrap().number, 3);
    std::fs::write(store.root().join("generation"), format!("2 {}\n", "0".repeat(16))).unwrap();
    assert_eq!(store.generation().unwrap().number, 2);
    store.release(&production(), &a, Source::Serve, NOW).unwrap();
    assert_eq!(store.generation().unwrap().number, 3);
    // A file that does not read is the store's fault.
    std::fs::write(store.root().join("generation"), "x").unwrap();
    assert_eq!(store.generation().unwrap_err().code(), "ota_store_invalid");
}

/// Review of Task 14 (the reconcile): each command and each server start reconciles the file `generation` with the
/// index. When the file is not the index's own pair (older: a change that stopped between its two renames; newer:
/// only index.json was put back), the file is written again; a file that does not read is written again too. A store
/// that does not exist is not made.
#[test]
fn the_reconcile_writes_a_generation_file_that_is_older_than_the_index() {
    let work = ferrobase_testlog::private_tempdir();
    let data = work.path().join("data");
    let store = Store::open(&data);
    store.reconcile_generation().unwrap();
    assert!(!data.exists(), "the reconcile makes no store");
    three_releases(&store, work.path());
    assert_eq!(store.generation().unwrap().number, 3);
    let nonce = store.read_index().unwrap().nonce;
    std::fs::write(store.root().join("generation"), format!("2 {nonce}\n")).unwrap();
    store.reconcile_generation().unwrap();
    assert_eq!(std::fs::read_to_string(store.root().join("generation")).unwrap(), format!("3 {nonce}\n"));
    std::fs::write(store.root().join("generation"), "x").unwrap();
    store.reconcile_generation().unwrap();
    assert_eq!(store.generation().unwrap().number, 3);
    // Review of Task 16, item 3: a file that is newer than the index (the operator put back only index.json from a
    // backup) is written again too, so that a server loads the index that is on the disk.
    std::fs::write(store.root().join("generation"), format!("9 {}\n", "1".repeat(16))).unwrap();
    store.reconcile_generation().unwrap();
    assert_eq!(std::fs::read_to_string(store.root().join("generation")).unwrap(), format!("3 {nonce}\n"));
    assert_eq!(store.read_index().unwrap().generation, 3);
}

/// Review of Task 13, finding 4: a rollback of a retired line is `line_retired`, with a fingerprint or without one.
#[test]
fn a_rollback_of_a_retired_line_is_line_retired() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    three_releases(&store, work.path());
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    let before = std::fs::read(store.root().join("index.json")).unwrap();
    for fingerprint in [Some(FINGERPRINT), None] {
        let error = store.rollback(&production(), Platform::Android, fingerprint, None).unwrap_err();
        assert_eq!(error.code(), "line_retired", "{fingerprint:?}: {error}");
        assert!(error.to_string().contains(FINGERPRINT), "{error}");
    }
    assert_eq!(std::fs::read(store.root().join("index.json")).unwrap(), before);
    // A publish sets the line active again, and then it rolls back.
    import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "d", Source::Publish);
    store.rollback(&production(), Platform::Android, None, None).unwrap();
}

/// Review of Task 13, finding 3: a line whose update lost its `native.json` does not block `retire`, `rollback` to
/// another release, or the status; a publish and the server stay strict.
#[test]
fn retire_rollback_and_status_work_beside_a_damaged_update() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let [a, b, c] = three_releases(&store, work.path());
    std::fs::remove_file(store.update_dir(&a).join("native.json")).unwrap();
    assert_eq!(store.read_index().unwrap_err().code(), "ota_store_invalid", "a strict read");
    let (index, damaged) = store.status().unwrap();
    assert_eq!(index.channels["production"]["android"][FINGERPRINT].current, c);
    assert_eq!(damaged.len(), 1, "{damaged:?}");
    assert_eq!(
        (damaged[0].channel.as_str(), damaged[0].platform, damaged[0].fingerprint.as_str(), damaged[0].update_id.as_str()),
        ("production", Platform::Android, FINGERPRINT, a.as_str())
    );
    assert!(damaged[0].reason.contains(&a), "{damaged:?}");
    assert_eq!(store.rollback(&production(), Platform::Android, None, None).unwrap().current, b);
    let error = store.rollback(&production(), Platform::Android, None, Some(&a)).unwrap_err();
    assert_eq!(error.code(), "ota_store_invalid", "the target must be in the store: {error}");
    store.retire(&production(), Platform::Android, FINGERPRINT).unwrap();
    assert!(!store.status().unwrap().0.channels["production"]["android"][FINGERPRINT].active);
    let dir = work.path().join("e");
    std::fs::create_dir_all(&dir).unwrap();
    hbc_bundle(&dir, "android", Some(FINGERPRINT), "e", 99);
    let error = store.import_and_release(&dir, PlainJs::Refuse, &production(), Source::Publish, NOW).unwrap_err();
    assert_eq!(error.code(), "ota_store_invalid", "a publish stays strict: {error}");
}

/// Review of Task 13, finding 5: a damaged record is replaced by `replace_ios_binary`, under the lock, with a line in
/// the audit file; the generation moves.
#[test]
fn a_damaged_record_is_replaced_with_an_audit_line() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    let path = store.root().join(format!("binaries/ios/{FINGERPRINT}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{").unwrap();
    assert_eq!(store.register_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap_err().code(), "ios_link_set_invalid");
    let generation = store.generation().unwrap().number;
    let old = store.replace_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    assert_eq!(old.as_deref(), Some("{"), "the text of the damaged record");
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), Some(groups(&["maps"])));
    assert_eq!(store.generation().unwrap().number, generation + 1);
    let audit = std::fs::read_to_string(store.root().join("audit.log")).unwrap();
    assert_eq!(audit.lines().count(), 1, "{audit}");
    assert!(audit.contains(FINGERPRINT) && audit.contains("replace") && audit.contains("maps"), "{audit}");
    // A replace with no record is a register: no audit line.
    assert_eq!(store.replace_ios_binary(OTHER_FINGERPRINT, &LinkedSet::All).unwrap(), None);
    assert_eq!(std::fs::read_to_string(store.root().join("audit.log")).unwrap().lines().count(), 1);
}

/// Runs `call` and gives its result and the lines of the test's log (`crate::log_lines`) that it logged.
fn logged<R>(log: &TestLog, call: impl FnOnce() -> R) -> (R, String) {
    let before = log.text().len();
    let result = call();
    (result, log.text()[before..].to_string())
}

/// Runs `call` and gives its result and the `WARN` lines of the test's log that it logged.
fn warnings<R>(log: &TestLog, call: impl FnOnce() -> R) -> (R, Vec<String>) {
    let (result, text) = logged(log, call);
    (result, text.lines().filter(|line| line.contains("WARN")).map(String::from).collect())
}

/// The lines of the store that a publish retired lines: an `INFO` line (review 17, item 8: `ota publish` writes the
/// warning on stderr, so the log line is info), and no `WARN` line for them.
fn retire_lines<R>(log: &TestLog, call: impl FnOnce() -> R) -> (R, Vec<String>) {
    let (result, text) = logged(log, call);
    let lines: Vec<String> = text.lines().filter(|line| line.contains("set these lines inactive")).map(String::from).collect();
    assert!(lines.iter().all(|line| line.contains("INFO")), "{lines:?}");
    (result, lines)
}

/// A warning line of the test's own thread, from a callsite that another thread with no capture hit first.
fn probe_warning() {
    tracing::warn!("probe: the callsite of this line is first hit by a thread with no capture");
}

/// The cause of a flaky warning test (Task 16 concern): `tracing` caches the interest of a callsite when a thread hits
/// it first. A thread with no subscriber caches "never" while one scoped subscriber is live, and the thread of that
/// subscriber then misses its own warning. The capture must see each line of its own thread all the same. The other
/// thread is detached: it is not in the span of this test, as the thread of another test.
#[test]
fn a_warning_is_caught_when_a_thread_with_no_capture_hit_its_callsite_first() {
    let log = test_log("ota_store::a_warning_is_caught_when_a_thread_with_no_capture_hit_its_callsite_first");
    let ((), warned) = warnings(&log, || {
        ferrobase_log::thread("another-test").spawn_detached(probe_warning).unwrap().join().unwrap();
        probe_warning();
    });
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("probe: the callsite"), "{warned:?}");
}

/// Ruling of 2026-12-10 (concern 2 of Task 12): `serve` owns the lines that it builds. A serve release of fingerprint
/// X sets X's line active, also when its update is in the list; `current` still does not move, and the other lines
/// keep their state. Each time that this sets an inactive line active is one warning, because it can undo `ota retire`.
#[test]
fn a_serve_release_sets_its_own_line_active_again() {
    let log = test_log("ota_store::a_serve_release_sets_its_own_line_active_again");
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let line = |fingerprint: &str| store.read_index().unwrap().channels["production"]["ios"][fingerprint].clone();
    let warning = format!("ota: serve set the line production ios {FINGERPRINT} active again");
    // A by serve, twice, and the operator rolls back to the first release of A.
    let a1 = import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "a1", Source::Serve);
    let a2 = import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "a2", Source::Serve);
    store.rollback(&production(), Platform::Ios, Some(FINGERPRINT), None).unwrap();
    assert_eq!(line(FINGERPRINT).current, a1);
    // B by serve (no line is set inactive by it: review of Task 15, item 2), and the operator retires A.
    import_and_release(&store, work.path(), &production(), "ios", OTHER_FINGERPRINT, "b", Source::Serve);
    assert!(line(FINGERPRINT).active);
    store.retire(&production(), Platform::Ios, FINGERPRINT).unwrap();
    assert!(!line(FINGERPRINT).active);
    assert!(line(OTHER_FINGERPRINT).active);

    // A's update again by serve (a server that builds A again): A is active, current of A stays, B stays active.
    let (released, warned) = warnings(&log, || store.release(&production(), &a2, Source::Serve, NOW + 5).unwrap());
    assert!(released.changed);
    assert_eq!(released.current, a1, "a serve release never undoes a release rollback");
    let a = line(FINGERPRINT);
    assert!(a.active);
    assert_eq!(a.current, a1);
    assert_eq!(ids(&store.read_index().unwrap(), "production", "ios", FINGERPRINT), [a1.clone(), a2.clone()]);
    assert!(line(OTHER_FINGERPRINT).active, "the other line keeps its state");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains(&warning), "{warned:?}");

    // An active line: a serve release of a listed update changes nothing and warns nothing.
    let (released, warned) = warnings(&log, || store.release(&production(), &a2, Source::Serve, NOW + 6).unwrap());
    assert!(!released.changed);
    assert!(warned.is_empty(), "{warned:?}");

    // The operator retires A; a serve release to A sets it active again, with one warning.
    store.retire(&production(), Platform::Ios, FINGERPRINT).unwrap();
    assert!(!line(FINGERPRINT).active);
    let (released, warned) = warnings(&log, || store.release(&production(), &a1, Source::Serve, NOW + 7).unwrap());
    assert!(released.changed);
    assert!(line(FINGERPRINT).active);
    assert_eq!(line(FINGERPRINT).current, a1);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains(&warning), "{warned:?}");

    // A new release of serve into the retired line of A sets it active too, with one warning.
    store.retire(&production(), Platform::Ios, FINGERPRINT).unwrap();
    let a3 = import(&store, work.path(), "ios", FINGERPRINT, "a3");
    let (released, warned) = warnings(&log, || store.release(&production(), &a3, Source::Serve, NOW + 8).unwrap());
    assert!(released.changed);
    assert_eq!(released.current, a3);
    assert!(line(FINGERPRINT).active);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains(&warning), "{warned:?}");
}

/// Review of Task 15, item 1: the file `generation` holds the counter and a random nonce that each commit of the index
/// writes, and the index holds the same nonce. So a store whose counter comes back to the same number (a backup put
/// back, then as many changes) has another pair.
#[test]
fn each_commit_writes_a_new_nonce_into_the_index_and_the_generation_file() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    let pair = |store: &Store| {
        let generation = store.generation().unwrap();
        let index = store.read_index().unwrap();
        assert_eq!((generation.number, generation.nonce.as_str()), (index.generation, index.nonce.as_str()));
        let file = std::fs::read_to_string(store.root().join("generation")).unwrap();
        assert_eq!(file, format!("{} {}\n", index.generation, index.nonce));
        assert_eq!(index.nonce.len(), 16, "{file:?}");
        assert!(index.nonce.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{file:?}");
        generation
    };
    store.register_ios_binary(FINGERPRINT, &LinkedSet::All).unwrap();
    let first = pair(&store);
    assert_eq!(first.number, 1);
    // No change: the same pair.
    let [a, b, _] = three_releases(&store, work.path());
    let three = pair(&store);
    store.release(&production(), &b, Source::Serve, NOW).unwrap();
    assert_eq!(pair(&store), three);
    let later = three;
    assert_eq!(later.number, 4);
    assert_ne!(later.nonce, first.nonce);
    // The reconcile: a file of the same number and another nonce is written again from the index.
    std::fs::write(store.root().join("generation"), format!("4 {}\n", "0".repeat(16))).unwrap();
    store.reconcile_generation().unwrap();
    assert_eq!(pair(&store), later);
    // A backup of the store put back, and as many changes again: the number comes back, the nonce does not.
    let backup = (std::fs::read(store.root().join("index.json")).unwrap(), std::fs::read(store.root().join("generation")).unwrap());
    store.rollback(&production(), Platform::Android, None, Some(&a)).unwrap();
    let after = pair(&store);
    std::fs::write(store.root().join("index.json"), &backup.0).unwrap();
    std::fs::write(store.root().join("generation"), &backup.1).unwrap();
    store.rollback(&production(), Platform::Android, None, Some(&a)).unwrap();
    let again = pair(&store);
    assert_eq!(again.number, after.number);
    assert_ne!(again.nonce, after.nonce);
    // A file that is not `<number> <nonce>` does not read.
    for text in ["4\n", "4 xyz\n", "4  0000000000000000\n", "4 0000000000000000"] {
        std::fs::write(store.root().join("generation"), text).unwrap();
        assert_eq!(store.generation().unwrap_err().code(), "ota_store_invalid", "{text:?}");
    }
}

/// Review of Task 15, item 2: a `serve` release never sets another line inactive (it activates only its own line). A
/// `publish` that makes a new line sets each other line of the channel and platform inactive, with one log line (info:
/// the command writes the warning) that names each of them. Other tests of this file make new lines with no capture on their thread, so the callsite
/// of that warning is often first hit by them.
#[test]
fn only_a_new_line_of_publish_retires_the_other_lines() {
    let log = test_log("ota_store::only_a_new_line_of_publish_retires_the_other_lines");
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let active = |fingerprint: &str| store.read_index().unwrap().channels["production"]["ios"][fingerprint].active;
    import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "a", Source::Serve);
    import_and_release(&store, work.path(), &production(), "ios", OTHER_FINGERPRINT, "b", Source::Serve);
    assert!(active(FINGERPRINT) && active(OTHER_FINGERPRINT), "a serve release retires no line");
    import_and_release(&store, work.path(), &production(), "android", FINGERPRINT, "android", Source::Serve);
    import_and_release(&store, work.path(), &"staging".parse().unwrap(), "ios", FINGERPRINT, "staging", Source::Serve);

    let third = import(&store, work.path(), "ios", THIRD_FINGERPRINT, "c");
    let (_, warned) = retire_lines(&log, || store.release(&production(), &third, Source::Publish, NOW).unwrap());
    assert_eq!(warned.len(), 1, "{warned:?}");
    for fingerprint in [FINGERPRINT, OTHER_FINGERPRINT] {
        assert!(warned[0].contains(&format!("production ios {fingerprint}")), "{warned:?}");
    }
    assert!(active(THIRD_FINGERPRINT));
    assert!(!active(FINGERPRINT) && !active(OTHER_FINGERPRINT), "a new line of publish retires the others");
    let index = store.read_index().unwrap();
    assert!(index.channels["production"]["android"][FINGERPRINT].active, "another platform");
    assert!(index.channels["staging"]["ios"][FINGERPRINT].active, "another channel");
    // A publish to an existing line retires nothing.
    import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "d", Source::Publish);
    assert!(active(FINGERPRINT) && active(THIRD_FINGERPRINT));
}

/// Review of Task 16, item 2: `Released` names the lines that a publish retired, and the warning comes only after the
/// commit: a publish whose index write fails warns nothing (it retired nothing).
#[test]
fn a_publish_names_what_it_retired_and_warns_only_after_its_commit() {
    use std::os::unix::fs::PermissionsExt;
    let log = test_log("ota_store::a_publish_names_what_it_retired_and_warns_only_after_its_commit");
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    import_and_release(&store, work.path(), &production(), "ios", FINGERPRINT, "a", Source::Publish);
    let other = import(&store, work.path(), "ios", OTHER_FINGERPRINT, "b");
    // The index cannot be written: the store directory is read-only (its lock file exists).
    let root = store.root().to_path_buf();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (result, warned) = retire_lines(&log, || store.release(&production(), &other, Source::Publish, NOW));
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(result.unwrap_err().code(), "io_error");
    assert!(warned.is_empty(), "a failed publish warned: {warned:?}");
    assert!(store.read_index().unwrap().channels["production"]["ios"][FINGERPRINT].active);

    let (released, warned) = retire_lines(&log, || store.release(&production(), &other, Source::Publish, NOW).unwrap());
    assert_eq!(released.retired, [FINGERPRINT.to_string()]);
    assert_eq!(warned.len(), 1, "{warned:?}");
    let (released, _) = warnings(&log, || store.release(&production(), &other, Source::Publish, NOW).unwrap());
    assert!(released.retired.is_empty());
}

/// Review of Task 15, item 3: a rollback to a release that the link-set record of its iOS fingerprint does not hold
/// (the record was replaced by a narrower one after the release) is refused with `ota_record_conflict`.
#[test]
fn a_rollback_to_a_release_that_the_record_does_not_fit_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(FINGERPRINT, &groups(&["maps", "media"])).unwrap();
    for (label, used) in [("r1", &["maps", "media"][..]), ("r2", &["maps"][..])] {
        let dir = ios_bundle(work.path(), FINGERPRINT, label, used);
        store.import_and_release(&dir, PlainJs::Refuse, &production(), Source::Publish, NOW).unwrap();
    }
    store.replace_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    let current = store.read_index().unwrap().channels["production"]["ios"][FINGERPRINT].current.clone();
    let error = store.rollback(&production(), Platform::Ios, Some(FINGERPRINT), None).unwrap_err();
    assert_eq!(error.code(), "ota_record_conflict", "{error}");
    assert!(error.to_string().contains("media"), "{error}");
    assert_eq!(store.read_index().unwrap().channels["production"]["ios"][FINGERPRINT].current, current, "nothing moved");
}

/// Review of Task 15, item 3: the check of the live releases of a new record does not skip a current release whose
/// `native.json` does not read: the record is refused.
#[test]
fn a_new_record_beside_a_live_release_that_does_not_read_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let store = Store::open(&work.path().join("data"));
    store.register_ios_binary(FINGERPRINT, &groups(&["maps"])).unwrap();
    let dir = ios_bundle(work.path(), FINGERPRINT, "r1", &["maps"]);
    let (imported, _) = store.import_and_release(&dir, PlainJs::Refuse, &production(), Source::Publish, NOW).unwrap();
    std::fs::write(store.update_dir(&imported.update_id).join("native.json"), "{").unwrap();
    let error = store.replace_ios_binary(FINGERPRINT, &groups(&[])).unwrap_err();
    assert_eq!(error.code(), "ota_record_conflict", "{error}");
    assert!(error.to_string().contains(&imported.update_id), "{error}");
    assert_eq!(store.ios_binary(FINGERPRINT).unwrap(), Some(groups(&["maps"])), "the record stays");
}

/// Review of Task 15, item 4: an `index.json` larger than the cap (64 MiB) is a damaged index, read no further.
#[test]
fn an_index_over_the_size_cap_is_ota_store_invalid() {
    let work = ferrobase_testlog::private_tempdir();
    let store = open_store(&work.path().join("data"));
    let file = std::fs::OpenOptions::new().write(true).truncate(true).open(store.root().join("index.json")).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    let error = store.read_index().unwrap_err();
    assert_eq!(error.code(), "ota_store_invalid", "{error}");
    assert!(error.to_string().contains("64 MiB"), "{error}");
}
