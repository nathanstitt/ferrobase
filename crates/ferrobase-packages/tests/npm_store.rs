//! Tests of the integrity value, the safe unpack and the store (plan 4g, Task 3).

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use ferrobase_packages::npm::rawtar::{RawEntry, raw_tgz, tgz};
use ferrobase_packages::npm::store::make_writable_for_tests;
use ferrobase_packages::npm::{Integrity, Store, StoreError, TarballError, UnpackLimits};

const MIB: usize = 1024 * 1024;

const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 256 * 1024 * 1024, max_entries: 100_000 };

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("mode");
    dir
}

/// A data directory below a private parent; its store entries are made writable before the tempdir drops.
struct Data {
    parent: tempfile::TempDir,
}

impl Data {
    fn new() -> Data {
        let data = Data { parent: private_dir() };
        fs::create_dir(data.path()).expect("data dir");
        fs::set_permissions(data.path(), fs::Permissions::from_mode(0o700)).expect("data mode");
        data
    }

    fn path(&self) -> PathBuf {
        self.parent.path().join("data")
    }

    fn store(&self) -> Store {
        Store::open(&self.path()).expect("open the store")
    }

    fn store_dir(&self, part: &str) -> PathBuf {
        self.path().join("packages/store").join(part)
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        // A failure here leaves a tempdir that cannot drop; the test has its own result.
        let _ = make_writable_for_tests(&self.path());
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(dir).expect("read dir").map(|item| item.expect("item").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// Each path below `dir` (links not followed) whose last part is `name`.
fn find_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for item in fs::read_dir(&next).expect("read dir") {
            let item = item.expect("item");
            let path = item.path();
            if item.file_name() == name {
                found.push(path.clone());
            }
            if item.file_type().expect("type").is_dir() {
                stack.push(path);
            }
        }
    }
    found
}

fn tarball_error(result: Result<PathBuf, StoreError>) -> TarballError {
    match result {
        Err(StoreError::Tarball(error)) => error,
        other => panic!("expected a tarball error, got {other:?}"),
    }
}

fn put(data: &Data, tgz: &[u8], limits: &UnpackLimits) -> Result<PathBuf, StoreError> {
    data.store().put(&Integrity::of_bytes(tgz), tgz, limits)
}

fn package_json() -> RawEntry {
    RawEntry::File(b("package/package.json"), b("{\"name\":\"a\",\"version\":\"1.0.0\"}"))
}

fn assert_nothing_written(data: &Data) {
    assert!(names_in(&data.store_dir("sha512")).is_empty(), "an entry in store/sha512");
    assert!(names_in(&data.store_dir("tmp")).is_empty(), "a directory left in store/tmp");
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).expect("metadata").permissions().mode() & 0o7777
}

fn b(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

/// What the reader gives for one entry: the path, the type, the link target and the data.
type Seen = (Vec<u8>, u8, Option<Vec<u8>>, Vec<u8>);

/// Fact B5: each raw entry reaches the reader of `tar` with its raw path and its type.
#[test]
fn raw_entries_reach_the_reader() {
    let long = format!("package/{}/x.js", "d".repeat(150));
    let tgz = raw_tgz(&[
        RawEntry::File(b("../x"), b("one")),
        RawEntry::File(b("/x"), b("")),
        RawEntry::Symlink(b("package/l"), b("../../..")),
        RawEntry::HardLink(b("package/h"), b("package/a.js")),
        RawEntry::CharDevice(b("package/c")),
        RawEntry::Fifo(b("package/f")),
        RawEntry::Sparse(b("package/s")),
        RawEntry::Dir(b("package/d")),
        RawEntry::File(long.clone().into_bytes(), b("long")),
    ]);
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tgz.as_slice()));
    let mut seen: Vec<Seen> = Vec::new();
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let path = entry.path_bytes().into_owned();
        let link = entry.link_name_bytes().map(std::borrow::Cow::into_owned);
        let kind = entry.header().entry_type().as_byte();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).expect("data");
        seen.push((path, kind, link, data));
    }
    let expected: Vec<Seen> = vec![
        (b("../x"), b'0', None, b("one")),
        (b("/x"), b'0', None, b("")),
        (b("package/l"), b'2', Some(b("../../..")), b("")),
        (b("package/h"), b'1', Some(b("package/a.js")), b("")),
        (b("package/c"), b'3', None, b("")),
        (b("package/f"), b'6', None, b("")),
        (b("package/s"), b'S', None, b("")),
        (b("package/d"), b'5', None, b("")),
        (long.into_bytes(), b'0', None, b("long")),
    ];
    assert_eq!(seen, expected);
}

/// Fact B3: a directory renamed from `store/tmp/<id>` to `store/sha512/aa/bb/<hex>` and then set to 0555 with its
/// files 0444 can be hard-linked from, cannot be written, and is deleted only after it is made writable again.
#[test]
fn a_read_only_entry_links_and_trims() {
    let data = private_dir();
    let tmp = data.path().join("store/tmp/01ID");
    fs::create_dir_all(tmp.join("lib")).expect("tmp");
    fs::write(tmp.join("lib/a.js"), "a").expect("file");
    fs::set_permissions(tmp.join("lib/a.js"), fs::Permissions::from_mode(0o444)).expect("file mode");
    fs::set_permissions(tmp.join("lib"), fs::Permissions::from_mode(0o555)).expect("lib mode");
    let parent = data.path().join("store/sha512/aa/bb");
    fs::create_dir_all(&parent).expect("parents");
    let entry = parent.join("aabbcc");
    fs::rename(&tmp, &entry).expect("rename of a writable directory with a read-only child");
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o555)).expect("entry mode");

    let links = data.path().join("modules");
    fs::create_dir(&links).expect("modules");
    fs::hard_link(entry.join("lib/a.js"), links.join("a.js")).expect("a hard link of a read-only file");
    assert_eq!(fs::read_to_string(links.join("a.js")).expect("read"), "a");

    assert!(fs::OpenOptions::new().write(true).open(entry.join("lib/a.js")).is_err(), "a read-only file opened for write");
    assert!(fs::write(entry.join("new.js"), "x").is_err(), "a file made in a read-only directory");
    assert!(fs::remove_dir_all(&entry).is_err(), "a read-only entry deleted");
    assert!(entry.join("lib/a.js").exists());

    for dir in [&entry, &entry.join("lib")] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).expect("writable dir");
    }
    fs::set_permissions(entry.join("lib/a.js"), fs::Permissions::from_mode(0o644)).expect("writable file");
    fs::remove_dir_all(&entry).expect("delete after the entry is writable");
    assert!(!entry.exists());
    assert_eq!(mode_of(&links.join("a.js")), 0o644, "the hard link shares the mode of the inode");
}

const ABC_SHA512: &str = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                          2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";

#[test]
fn integrity_reads_sha512_and_refuses_sha1_only() {
    let bytes64: Vec<u8> = (0..64).collect();
    let b64 = data_encoding::BASE64.encode(&bytes64);
    let sri = format!("sha512-{b64}");
    let integrity = Integrity::parse(&sri).expect("a sha512 value");
    assert_eq!(integrity.to_sri(), sri);
    assert_eq!(integrity.hex().len(), 128);
    assert!(integrity.hex().starts_with("000102030405"));

    let sha1 = data_encoding::BASE64.encode(&[9_u8; 20]);
    let both = Integrity::parse(&format!("sha1-{sha1} sha512-{b64}")).expect("sha512 beside sha1");
    assert_eq!(both, integrity);

    let code = |text: &str| Integrity::parse(text).err().map(|error| error.code);
    assert_eq!(code(&format!("sha1-{sha1}")), Some("npm_integrity_missing"));
    assert_eq!(code(""), Some("npm_integrity_missing"));
    assert_eq!(code("sha512-!!!"), Some("npm_metadata"));
    let short = data_encoding::BASE64.encode(&[1_u8; 32]);
    assert_eq!(code(&format!("sha512-{short}")), Some("npm_metadata"));

    let abc = Integrity::of_bytes(b"abc");
    assert_eq!(abc.hex(), ABC_SHA512);
    assert!(abc.matches(b"abc"));
    assert!(!abc.matches(b"abd"));
    assert_eq!(Integrity::parse(&abc.to_sri()).expect("round trip"), abc);
    assert_eq!(format!("{abc:?}"), "sha512-ddaf35a19361…");
}

/// An SRI text with two `sha512` values passes when any one matches (the SRI rule); the store files the entry by the
/// value that matched, and finds it by the whole text.
#[test]
fn integrity_matches_any_sha512_value() {
    let tgz = raw_tgz(&[package_json()]);
    let other = Integrity::of_bytes(b"other bytes");
    let actual = Integrity::of_bytes(&tgz);
    let both = Integrity::parse(&format!("{} {}", other.to_sri(), actual.to_sri())).expect("two values");
    assert!(both.matches(&tgz), "the second value matches");
    assert!(both.matches(b"other bytes"), "the first value matches");
    assert!(!both.matches(b"neither"));
    assert_eq!(Integrity::parse(&both.to_sri()).expect("round trip"), both, "the SRI text keeps both values");

    let data = Data::new();
    let store = data.store();
    assert!(!store.contains(&both));
    let entry = store.put(&both, &tgz, &LIMITS).expect("put with the second value");
    assert_eq!(entry, store.entry_dir(&actual), "filed by the value that matched");
    assert!(store.contains(&both) && store.contains(&actual));
    assert_eq!(store.entry_dir(&both), entry);
    // The twin: a text whose values all differ is refused.
    let neither = Integrity::parse(&format!("{} {}", other.to_sri(), Integrity::of_bytes(b"x").to_sri())).expect("two values");
    assert!(matches!(store.put(&neither, &tgz, &LIMITS), Err(StoreError::Mismatch)));
}

#[test]
fn a_tarball_unpacks_without_its_first_part() {
    let data = Data::new();
    // The directory entries that tools other than `npm pack` write; the one of the first part is the entry itself.
    let tgz = raw_tgz(&[
        RawEntry::Dir(b("package/")),
        package_json(),
        RawEntry::Dir(b("package/lib/")),
        RawEntry::File(b("package/lib/a.js"), b("export const a = 1\n")),
        RawEntry::Symlink(b("package/lib/link.js"), b("a.js")),
    ]);
    let integrity = Integrity::of_bytes(&tgz);
    let hex = integrity.hex();
    let store = data.store();
    let entry = store.put(&integrity, &tgz, &LIMITS).expect("put");
    let expected = data.store_dir("sha512").join(&hex[0..2]).join(&hex[2..4]).join(&hex);
    assert_eq!(entry, expected);
    assert_eq!(store.entry_dir(&integrity), expected);
    assert!(store.contains(&integrity));

    assert_eq!(names_in(&entry), ["lib", "package.json"]);
    assert_eq!(names_in(&entry.join("lib")), ["a.js", "link.js"]);
    assert_eq!(fs::read_to_string(entry.join("lib/a.js")).expect("a.js"), "export const a = 1\n");
    assert_eq!(fs::read_link(entry.join("lib/link.js")).expect("link"), Path::new("a.js"));
    assert_eq!(mode_of(&entry.join("package.json")), 0o444);
    assert_eq!(mode_of(&entry.join("lib/a.js")), 0o444);
    assert_eq!(mode_of(&entry), 0o555);
    assert_eq!(mode_of(&entry.join("lib")), 0o555);
    assert!(names_in(&data.store_dir("tmp")).is_empty());

    let inode = fs::metadata(entry.join("package.json")).expect("metadata").ino();
    let again = store.put(&integrity, &tgz, &LIMITS).expect("put again");
    assert_eq!(again, entry);
    assert_eq!(fs::metadata(entry.join("package.json")).expect("metadata").ino(), inode);
    assert!(names_in(&data.store_dir("tmp")).is_empty());
}

#[test]
fn hostile_entries_are_refused() {
    let cases: Vec<(&str, Vec<RawEntry>, &str)> = vec![
        ("dot dot", vec![RawEntry::File(b("../../x"), b("x"))], "../../x"),
        ("absolute", vec![RawEntry::File(b("/tmp/x"), b("x"))], "/tmp/x"),
        ("inner dot dot", vec![RawEntry::File(b("a/../../x"), b("x"))], "a/../../x"),
        ("first part alone", vec![RawEntry::File(b("package"), b("x"))], "package"),
        ("hard link", vec![RawEntry::HardLink(b("package/h"), b("package/a.js"))], "package/h"),
        ("char device", vec![RawEntry::CharDevice(b("package/c"))], "package/c"),
        ("fifo", vec![RawEntry::Fifo(b("package/f"))], "package/f"),
        ("sparse", vec![RawEntry::Sparse(b("package/s"))], "package/s"),
        ("link out", vec![RawEntry::Symlink(b("package/l"), b("../../.."))], "package/l"),
        ("control", vec![RawEntry::File(b("package/a\u{1}b"), b("x"))], "package/a"),
        ("long", vec![RawEntry::File(format!("package/{}", "y".repeat(1100)).into_bytes(), b("x"))], "package/yyy"),
        ("case twins", vec![RawEntry::File(b("package/A.js"), b("a")), RawEntry::File(b("package/a.js"), b("b"))], "package/a.js"),
    ];
    for (label, hostile, named) in cases {
        let data = Data::new();
        let mut entries = vec![package_json(), RawEntry::File(b("package/a.js"), b("a"))];
        if label == "case twins" {
            entries.pop();
        }
        entries.extend(hostile);
        let error = tarball_error(put(&data, &raw_tgz(&entries), &LIMITS));
        assert_eq!(error.code, "tarball_entry", "{label}: {error}");
        let entry = error.entry.clone().unwrap_or_default();
        assert!(entry.contains(named), "{label}: the error names {entry:?}");
        if label == "case twins" {
            // The check of the first read, not the file system of the test machine (a case-insensitive one also
            // refuses the second file).
            assert!(error.reason.contains("ignores case"), "{label}: {error}");
        }
        assert_nothing_written(&data);
        assert!(find_named(data.parent.path(), "x").is_empty(), "{label}: a file named x was written");
    }
}

#[test]
fn a_link_inside_passes() {
    let data = Data::new();
    let tgz = raw_tgz(&[package_json(), RawEntry::Symlink(b("package/lib"), b("sub")), RawEntry::File(b("package/sub/x"), b("x"))]);
    let entry = put(&data, &tgz, &LIMITS).expect("a link inside the entry");
    assert_eq!(fs::read_link(entry.join("lib")).expect("link"), Path::new("sub"));
    assert_eq!(fs::read_to_string(entry.join("lib/x")).expect("through the link"), "x");
}

#[test]
fn a_bomb_stops_at_the_limit() {
    let big = tgz(&[("big".to_owned(), vec![0_u8; 3 * MIB])]);
    let small = UnpackLimits { max_bytes: 2 * 1024 * 1024, max_entries: 100 };
    let data = Data::new();
    let error = tarball_error(put(&data, &big, &small));
    assert_eq!(error.code, "tarball_too_large", "{error}");
    assert_nothing_written(&data);
    let roomy = UnpackLimits { max_bytes: 4 * 1024 * 1024, max_entries: 100 };
    put(&data, &big, &roomy).expect("3 MiB under a limit of 4 MiB");

    // A long name is read whole by `tar` before the entry comes out: only the count of the stream stops it.
    let long_name = raw_tgz(&[RawEntry::File([b"package/".as_slice(), &vec![b'n'; 3 * MIB]].concat(), b("x"))]);
    let data = Data::new();
    let error = tarball_error(put(&data, &long_name, &small));
    assert_eq!(error.code, "tarball_too_large", "{error}");
    assert_nothing_written(&data);

    let files: Vec<(String, Vec<u8>)> = (0..11).map(|index| (format!("f{index:02}.js"), b("x"))).collect();
    let eleven = tgz(&files);
    let ten = UnpackLimits { max_bytes: 4 * 1024 * 1024, max_entries: 10 };
    let data = Data::new();
    let error = tarball_error(put(&data, &eleven, &ten));
    assert_eq!(error.code, "tarball_too_large", "{error}");
    assert_nothing_written(&data);
    let eleven_ok = UnpackLimits { max_bytes: 4 * 1024 * 1024, max_entries: 11 };
    let entry = put(&data, &eleven, &eleven_ok).expect("11 entries under a limit of 11");
    assert_eq!(names_in(&entry).len(), 11);
}

#[test]
fn a_wrong_integrity_writes_nothing() {
    let data = Data::new();
    let tgz = tgz(&[("package.json".to_owned(), b("{}"))]);
    let wrong = Integrity::of_bytes(b"other bytes");
    let result = data.store().put(&wrong, &tgz, &LIMITS);
    assert!(matches!(result, Err(StoreError::Mismatch)), "{result:?}");
    assert_nothing_written(&data);
    assert!(!data.store().contains(&wrong));

    let not_gzip = b"this is not a gzip stream".to_vec();
    let error = tarball_error(put(&data, &not_gzip, &LIMITS));
    assert_eq!(error.code, "tarball_format", "{error}");
    assert_nothing_written(&data);

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, &[7_u8; 1024]).expect("write");
    let gzip_not_tar = encoder.finish().expect("finish");
    let error = tarball_error(put(&data, &gzip_not_tar, &LIMITS));
    assert_eq!(error.code, "tarball_format", "{error}");
    assert_nothing_written(&data);

    put(&data, &tgz, &LIMITS).expect("the right integrity");
}

#[test]
fn the_trim_keeps_what_is_named() {
    let data = Data::new();
    let store = data.store();
    let tarballs: Vec<Vec<u8>> = ["one", "two", "three"].iter().map(|text| tgz(&[("index.js".to_owned(), b(text))])).collect();
    let mut hexes = Vec::new();
    for tgz in &tarballs {
        let integrity = Integrity::of_bytes(tgz);
        store.put(&integrity, tgz, &LIMITS).expect("put");
        hexes.push(integrity.hex());
    }
    let kept = store.entry_dir(&Integrity::of_bytes(&tarballs[1]));
    let left = data.store_dir("tmp").join("01LEFTOVER");
    fs::create_dir_all(left.join("sub")).expect("leftover");
    fs::write(left.join("sub/file"), "x").expect("leftover file");
    fs::set_permissions(left.join("sub"), fs::Permissions::from_mode(0o555)).expect("leftover mode");

    let keep: BTreeSet<String> = [hexes[1].clone()].into_iter().collect();
    let report = store.trim(&keep).expect("trim");
    let mut removed = vec![hexes[0].clone(), hexes[2].clone()];
    removed.sort();
    assert_eq!(report.removed, removed);
    for gone in [&tarballs[0], &tarballs[2]] {
        let integrity = Integrity::of_bytes(gone);
        assert!(!store.contains(&integrity));
        assert!(!store.entry_dir(&integrity).exists());
    }
    assert!(store.contains(&Integrity::of_bytes(&tarballs[1])));
    assert_eq!(fs::read_to_string(kept.join("index.js")).expect("kept file"), "two");
    assert_eq!(mode_of(&kept), 0o555);
    assert_eq!(mode_of(&kept.join("index.js")), 0o444);
    assert!(names_in(&data.store_dir("tmp")).is_empty(), "store/tmp is empty after the trim");
}

#[test]
fn a_link_chain_is_refused() {
    let data = Data::new();
    let chain = raw_tgz(&[package_json(), RawEntry::Symlink(b("package/r/q"), b(".")), RawEntry::Symlink(b("package/r/p"), b("q/../.."))]);
    let error = tarball_error(put(&data, &chain, &LIMITS));
    assert_eq!(error.code, "tarball_entry", "{error}");
    assert!(error.entry.clone().unwrap_or_default().contains("r/p"), "{error}");
    assert_nothing_written(&data);

    let twin = raw_tgz(&[package_json(), RawEntry::File(b("package/x"), b("x")), RawEntry::Symlink(b("package/r/p"), b("../x"))]);
    let entry = put(&data, &twin, &LIMITS).expect("a link to a file of the entry");
    assert_eq!(fs::read_link(entry.join("r/p")).expect("link"), Path::new("../x"));

    // A file system that ignores normalization (APFS) makes the NFD `é` of the second target the NFC link `é`: the
    // chain would leave the entry. A link with a non-ASCII byte in its path or its target is refused.
    let unicode_chains: [(Vec<RawEntry>, &str); 2] = [
        (
            vec![
                package_json(),
                RawEntry::Symlink(b("package/a/\u{e9}"), b("..")),
                RawEntry::Symlink(b("package/a/p"), b("e\u{301}/../..")),
            ],
            "package/a/\u{e9}",
        ),
        (vec![package_json(), RawEntry::Symlink(b("package/a/p"), b("e\u{301}/../.."))], "package/a/p"),
    ];
    for (entries, named) in unicode_chains {
        let data = Data::new();
        let error = tarball_error(put(&data, &raw_tgz(&entries), &LIMITS));
        assert_eq!(error.code, "tarball_entry", "{error}");
        assert!(error.entry.clone().unwrap_or_default().contains(named), "{error}");
        assert!(error.reason.contains("non-ASCII"), "{error}");
        assert_nothing_written(&data);
    }
    let data = Data::new();
    let ascii_twin = raw_tgz(&[
        package_json(),
        RawEntry::File(b("package/\u{e9}t\u{e9}.txt"), b("a non-ASCII file is accepted")),
        RawEntry::File(b("package/x"), b("x")),
        RawEntry::Symlink(b("package/a/e"), b("../x")),
    ]);
    let entry = put(&data, &ascii_twin, &LIMITS).expect("an ASCII link beside a non-ASCII file");
    assert_eq!(fs::read_link(entry.join("a/e")).expect("link"), Path::new("../x"));
    assert_eq!(fs::read_to_string(entry.join("a/e")).expect("through the link"), "x");
}

#[test]
fn a_v7_directory_is_a_directory() {
    let data = Data::new();
    let tgz = raw_tgz(&[package_json(), RawEntry::File(b("package/lib/"), b("")), RawEntry::File(b("package/lib/x.js"), b("x"))]);
    let entry = put(&data, &tgz, &LIMITS).expect("a v7 directory entry");
    assert!(fs::symlink_metadata(entry.join("lib")).expect("lib").is_dir());
    assert_eq!(mode_of(&entry.join("lib")), 0o555);
    assert_eq!(fs::read_to_string(entry.join("lib/x.js")).expect("x.js"), "x");
}

#[test]
fn a_found_entry_is_read_only_again() {
    // A stop between the rename and the last mode change leaves a writable top; a later put makes it read-only.
    let data = Data::new();
    let tgz = tgz(&[("package.json".to_owned(), b("{}"))]);
    let integrity = Integrity::of_bytes(&tgz);
    let store = data.store();
    let entry = store.put(&integrity, &tgz, &LIMITS).expect("put");
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).expect("writable top");
    let inode = fs::metadata(entry.join("package.json")).expect("metadata").ino();
    let again = store.put(&integrity, &tgz, &LIMITS).expect("put again");
    assert_eq!(again, entry);
    assert_eq!(mode_of(&entry), 0o555);
    assert_eq!(fs::metadata(entry.join("package.json")).expect("metadata").ino(), inode);
}

#[test]
fn no_write_goes_through_a_link() {
    for entries in [
        vec![package_json(), RawEntry::Symlink(b("package/lib"), b("sub")), RawEntry::File(b("package/lib/x"), b("x"))],
        vec![package_json(), RawEntry::File(b("package/lib/x"), b("x")), RawEntry::Symlink(b("package/lib"), b("sub"))],
        vec![package_json(), RawEntry::Symlink(b("package/LIB"), b("sub")), RawEntry::File(b("package/lib/x"), b("x"))],
    ] {
        let data = Data::new();
        let error = tarball_error(put(&data, &raw_tgz(&entries), &LIMITS));
        assert_eq!(error.code, "tarball_entry", "{error}");
        assert!(error.entry.clone().unwrap_or_default().contains("lib/x"), "{error}");
        assert_nothing_written(&data);
        assert!(find_named(data.parent.path(), "x").is_empty());
    }
}
