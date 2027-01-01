//! Tests of the git archive unpack, the tree hash `ftree-sha512` and the git store namespace (lane git, Task 5); of the
//! git tree loader, its `package.json` and build checks, its budgets and the trust of git rows (lane git, Task 6).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::package_lock::{GitIdentity, LockRow};
use ferrobase_packages::npm::git::fake::{FakeComment, FakeCommit, FakeForge, FakeKind, FakeRepo, git_archive_tgz};
use ferrobase_packages::npm::git::{
    Forge, GIT_BUDGET, GitSettings, GitSpec, GitTree, GitWork, HttpForge, MAX_REPOS, Sha40, SubPath, TreeIntegrity, Trust, check_build,
    git_trust,
};
use ferrobase_packages::npm::rawtar::{RawEntry, raw_tgz};
use ferrobase_packages::npm::store::make_writable_for_tests;
use ferrobase_packages::npm::{GitUnpack, Integrity, NpmError, RowId, RowIntegrity, Store, StoreError, TarballError, UnpackLimits, row_id};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 256 * 1024 * 1024, max_entries: 100_000 };

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_SHA: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// The value of the files `a` "x", `b/c` "yz" and the link `l` -> `a`, computed by hand from the canonical input
/// (`printf 'ferrobase-tree-v1\nf\0a\01\0<hex of x>f\0b/c\02\0<hex of yz>l\0l\0a\0' | openssl dgst -sha512 -binary | base64`).
const VECTOR: &str = "ftree-sha512-CnziKJ8K00al4MLQUZWdtYtLGgbfeT1UMd8VjKIexMkg0nKLnG3liXV0NSFlASOWYNmxSbP2VRrl7JPtRqWAPg==";

/// A data directory below a private parent; its store entries are made writable before the tempdir drops.
struct Data {
    parent: tempfile::TempDir,
}

impl Data {
    fn new() -> Data {
        let data = Data { parent: ferrobase_testlog::private_tempdir() };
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

fn b(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

fn sha() -> Sha40 {
    Sha40::parse(SHA).expect("sha")
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).expect("metadata").permissions().mode() & 0o7777
}

fn comment(text: &str) -> RawEntry {
    RawEntry::PaxGlobal(vec![("comment".to_owned(), b(text))])
}

/// A git archive: the pax comment of [`SHA`], then `entries` as given.
fn archive(entries: Vec<RawEntry>) -> Vec<u8> {
    let mut all = vec![comment(SHA)];
    all.extend(entries);
    raw_tgz(&all)
}

fn file(path: &str, data: &str) -> RawEntry {
    RawEntry::File(b(path), b(data))
}

fn package_json(top: &str) -> RawEntry {
    file(&format!("{top}/package.json"), "{\"name\":\"lib\",\"version\":\"1.0.0\"}")
}

/// The unpack of `tgz` with the comment required and no `path:`.
fn put(
    data: &Data,
    expected: Option<&TreeIntegrity>,
    tgz: &[u8],
    subdir: Option<&SubPath>,
) -> Result<(PathBuf, TreeIntegrity), StoreError> {
    let sha = sha();
    let git = GitUnpack { subdir, sha: &sha, comment_required: true };
    data.store().put_tree(expected, tgz, &LIMITS, &git)
}

fn code_of(result: Result<(PathBuf, TreeIntegrity), StoreError>) -> &'static str {
    match result {
        Err(StoreError::Tarball(TarballError { code, .. })) => code,
        Err(StoreError::TreeMismatch) => "git_integrity_mismatch",
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Each path below `dir`, relative to it (links not followed), with `/` after a directory.
fn tree_of(dir: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for item in fs::read_dir(&next).expect("read dir") {
            let item = item.expect("item");
            let path = item.path();
            let relative = path.strip_prefix(dir).expect("below").to_string_lossy().into_owned();
            if item.file_type().expect("type").is_dir() {
                found.insert(format!("{relative}/"));
                stack.push(path);
            } else {
                found.insert(relative);
            }
        }
    }
    found
}

fn assert_nothing_written(data: &Data) {
    assert!(tree_of(&data.store_dir("ftree-sha512")).is_empty(), "an entry in store/ftree-sha512");
    assert!(tree_of(&data.store_dir("sha512")).is_empty(), "an entry in store/sha512");
    assert!(tree_of(&data.store_dir("tmp")).is_empty(), "a directory left in store/tmp");
}

/// `tgz` decompressed and compressed again at `level`: other archive bytes, the same tree.
fn regzip(tgz: &[u8], level: u32) -> Vec<u8> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(tgz).read_to_end(&mut tar).expect("gunzip");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(level));
    encoder.write_all(&tar).expect("gzip");
    encoder.finish().expect("finish")
}

fn vector_entries(top: &str) -> Vec<RawEntry> {
    vec![file(&format!("{top}/a"), "x"), file(&format!("{top}/b/c"), "yz"), RawEntry::Symlink(b(&format!("{top}/l")), b("a"))]
}

#[test]
fn the_tree_hash_is_canonical() {
    let data = Data::new();
    let tgz = archive(vector_entries("lib-0123"));
    let (entry, integrity) = put(&data, None, &tgz, None).expect("put the tree");
    assert_eq!(integrity.to_text(), VECTOR);
    assert_eq!(TreeIntegrity::parse(VECTOR).expect("parse"), integrity);
    let hex = integrity.hex();
    assert_eq!(hex.len(), 128);
    assert_eq!(entry, data.store_dir("ftree-sha512").join(&hex[0..2]).join(&hex[2..4]).join(&hex));
    assert_eq!(format!("{integrity:?}"), format!("ftree-sha512-{}…", &hex[..12]));
    assert_eq!(tree_of(&entry), BTreeSet::from(["a".to_owned(), "b/".to_owned(), "b/c".to_owned(), "l".to_owned()]));
    assert_eq!(fs::read_link(entry.join("l")).expect("link"), Path::new("a"));

    // Another order of the entries, another top directory, directory entries and another gzip level: one value.
    let mut reversed = vector_entries("acme-lib-0123456");
    reversed.reverse();
    reversed.insert(0, RawEntry::Dir(b("acme-lib-0123456/b/")));
    reversed.insert(0, RawEntry::Dir(b("acme-lib-0123456/")));
    for other in [archive(reversed), regzip(&tgz, 1), regzip(&tgz, 9)] {
        let fresh = Data::new();
        let (_, again) = put(&fresh, Some(&integrity), &other, None).expect("the same tree");
        assert_eq!(again, integrity);
    }
    // The twin: one byte of one file changes the value.
    let changed = archive(vec![file("lib-0123/a", "X"), file("lib-0123/b/c", "yz"), RawEntry::Symlink(b("lib-0123/l"), b("a"))]);
    let (_, other) = put(&Data::new(), None, &changed, None).expect("put");
    assert!(!other.matches(&integrity));
    assert!(integrity.matches(&TreeIntegrity::parse(VECTOR).expect("parse")));
}

#[test]
fn the_store_entry_is_read_only() {
    let data = Data::new();
    let tgz = archive(vector_entries("lib"));
    let (entry, _) = put(&data, None, &tgz, None).expect("put");
    assert_eq!(mode_of(&data.store_dir("ftree-sha512")), 0o700);
    assert_eq!(mode_of(&data.store_dir("tmp")), 0o700);
    assert_eq!(mode_of(&entry), 0o555);
    assert_eq!(mode_of(&entry.join("b")), 0o555);
    assert_eq!(mode_of(&entry.join("a")), 0o444);
    assert_eq!(mode_of(&entry.join("b/c")), 0o444);
    assert!(tree_of(&data.store_dir("tmp")).is_empty());
    // A second put of the tree keeps the entry.
    let (again, _) = put(&data, None, &regzip(&tgz, 1), None).expect("put again");
    assert_eq!(again, entry);
    assert!(tree_of(&data.store_dir("tmp")).is_empty());
}

#[test]
fn the_pax_comment_binds_the_commit() {
    let entries = || vec![package_json("lib"), file("lib/index.js", "1")];
    let missing = raw_tgz(&entries());
    let mut other_entries = vec![comment(OTHER_SHA)];
    other_entries.extend(entries());
    let other = raw_tgz(&other_entries);
    let mut twice_entries = vec![comment(SHA), comment(SHA)];
    twice_entries.extend(entries());
    let twice = raw_tgz(&twice_entries);
    let mut no_comment_entries = vec![RawEntry::PaxGlobal(vec![("mtime".to_owned(), b("0"))])];
    no_comment_entries.extend(entries());
    let no_comment = raw_tgz(&no_comment_entries);
    let sha = sha();
    let unpack = |tgz: &[u8], comment_required: bool| {
        let data = Data::new();
        let git = GitUnpack { subdir: None, sha: &sha, comment_required };
        let result = data.store().put_tree(None, tgz, &LIMITS, &git);
        if result.is_err() {
            assert_nothing_written(&data);
        }
        result.map(|_| ())
    };
    let code = |tgz: &[u8], comment_required: bool| match unpack(tgz, comment_required) {
        Err(StoreError::Tarball(error)) => error.code,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert_eq!(code(&missing, true), "git_archive_mismatch");
    assert_eq!(code(&no_comment, true), "git_archive_mismatch");
    assert_eq!(code(&other, true), "git_archive_mismatch");
    assert_eq!(code(&other, false), "git_archive_mismatch", "a comment is checked when it is there");
    assert_eq!(code(&twice, true), "git_archive_mismatch");
    unpack(&missing, false).expect("no comment, and none required");
    unpack(&no_comment, false).expect("no comment, and none required");
    unpack(&archive(entries()), true).expect("the comment of the commit");
}

/// A pax global header with `comment=<SHA>` and a padding record, of exactly `size` data bytes (at least 70).
fn global_of_size(size: usize) -> RawEntry {
    // The comment record is 52 bytes: `52 comment=<40 hex>\n`.
    let rest = size - 52;
    // The padding record is `<len> pad=<value>\n`: its length is the value, 6 bytes, and the digits of the length.
    let digits = (rest.to_string()).len();
    let value = rest - 6 - digits;
    RawEntry::PaxGlobal(vec![("comment".to_owned(), b(SHA)), ("pad".to_owned(), vec![b'p'; value])])
}

/// The data of the `g` header is read into memory, so it has a cap of its own: 64 KiB.
#[test]
fn a_large_pax_header_is_refused() {
    let entries = |global: RawEntry| raw_tgz(&[global, package_json("lib"), file("lib/index.js", "1")]);
    let over = entries(global_of_size(65_537));
    let data = Data::new();
    assert_eq!(code_of(put(&data, None, &over, None)), "tarball_too_large");
    assert_nothing_written(&data);
    // The twin: exactly 64 KiB passes, and its comment is read.
    put(&Data::new(), None, &entries(global_of_size(65_536)), None).expect("a header of 65 536 bytes");
}

/// A `g` header whose records do not parse is refused, also when no comment is required.
#[test]
fn a_malformed_pax_header_is_refused() {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(raw_tgz(&[comment(SHA), package_json("lib")]).as_slice()).read_to_end(&mut tar).expect("gunzip");
    // The data of the `g` header starts at byte 512: `52 comment=…`. A length of `99` runs past the data.
    assert_eq!(&tar[512..514], b"52");
    tar[512..514].copy_from_slice(b"99");
    let malformed = regzip_raw(&tar);
    let sha = sha();
    for comment_required in [true, false] {
        let data = Data::new();
        let git = GitUnpack { subdir: None, sha: &sha, comment_required };
        assert_eq!(code_of(data.store().put_tree(None, &malformed, &LIMITS, &git)), "tarball_format", "required {comment_required}");
        assert_nothing_written(&data);
    }
}

#[test]
fn two_first_parts_are_refused() {
    for entries in [
        vec![package_json("lib-1"), file("lib-2/index.js", "1")],
        vec![package_json("lib-1"), RawEntry::Dir(b("lib-2/"))],
        vec![package_json("lib-1"), file("LIB-1/index.js", "1")],
    ] {
        let data = Data::new();
        assert_eq!(code_of(put(&data, None, &archive(entries), None)), "tarball_entry");
        assert_nothing_written(&data);
    }
    // The twin: one first part passes; an npm tarball with two first parts keeps today's rule (RL3).
    put(&Data::new(), None, &archive(vec![package_json("lib-1"), file("lib-1/index.js", "1")]), None).expect("one first part");
    let npm = raw_tgz(&[file("package/package.json", "{}"), file("other/index.js", "1")]);
    Data::new().store().put(&Integrity::of_bytes(&npm), &npm, &LIMITS).expect("an npm tarball");
}

#[test]
fn path_writes_only_the_subdir() {
    let subdir = SubPath::parse("packages/lib").expect("subdir");
    let monorepo = |extra: Vec<RawEntry>| {
        let mut entries = vec![
            file("repo/README.md", "readme"),
            file("repo/package.json", "{\"name\":\"root\"}"),
            RawEntry::Dir(b("repo/packages/")),
            RawEntry::Dir(b("repo/packages/lib/")),
            package_json("repo/packages/lib"),
            file("repo/packages/lib/src/index.js", "1"),
            RawEntry::Symlink(b("repo/packages/lib/main.js"), b("src/index.js")),
            file("repo/packages/other/x.js", "x"),
            RawEntry::Symlink(b("repo/packages/other/up"), b("../..")),
        ];
        entries.extend(extra);
        archive(entries)
    };
    let data = Data::new();
    let (entry, integrity) = put(&data, None, &monorepo(Vec::new()), Some(&subdir)).expect("put the subdir");
    let expected = BTreeSet::from(["package.json", "src/", "src/index.js", "main.js"].map(str::to_owned));
    assert_eq!(tree_of(&entry), expected);
    assert_eq!(fs::read_to_string(entry.join("package.json")).expect("package.json"), "{\"name\":\"lib\",\"version\":\"1.0.0\"}");
    // The paths of the hash are relative to the `path:` directory: the same files at the top give the same value.
    let top = archive(vec![package_json("lib"), file("lib/src/index.js", "1"), RawEntry::Symlink(b("lib/main.js"), b("src/index.js"))]);
    let (_, at_top) = put(&Data::new(), None, &top, None).expect("put the top");
    assert_eq!(at_top, integrity);

    let refusals: Vec<(&str, Vec<u8>, Option<&SubPath>, &str)> = vec![
        (
            "a link out of the subdir",
            monorepo(vec![RawEntry::Symlink(b("repo/packages/lib/o"), b("../other"))]),
            Some(&subdir),
            "tarball_entry",
        ),
        (
            "the subdir is a link",
            archive(vec![RawEntry::Symlink(b("repo/packages"), b("elsewhere")), package_json("repo/packages/lib")]),
            Some(&subdir),
            "tarball_entry",
        ),
        ("the subdir is a file", archive(vec![file("repo/packages/lib", "x"), package_json("repo/other")]), Some(&subdir), "tarball_entry"),
        (
            "no entry under the subdir",
            archive(vec![package_json("repo"), file("repo/packages/other/x.js", "x")]),
            Some(&subdir),
            "git_path",
        ),
        (
            "no package.json at the top of the subdir",
            archive(vec![package_json("repo"), package_json("repo/packages/lib/src"), file("repo/packages/lib/index.js", "1")]),
            Some(&subdir),
            "git_path",
        ),
        (
            "a package.json that is a link",
            archive(vec![
                file("repo/packages/lib/real.json", "{}"),
                RawEntry::Symlink(b("repo/packages/lib/package.json"), b("real.json")),
            ]),
            Some(&subdir),
            "git_path",
        ),
        ("an outside entry is path-checked", monorepo(vec![file("repo/packages/../../x", "x")]), Some(&subdir), "tarball_entry"),
        ("an outside entry type is checked", monorepo(vec![RawEntry::Fifo(b("repo/packages/other/f"))]), Some(&subdir), "tarball_entry"),
    ];
    for (label, tgz, subdir, code) in refusals {
        let data = Data::new();
        assert_eq!(code_of(put(&data, None, &tgz, subdir)), code, "{label}");
        assert_nothing_written(&data);
    }

    // The entries outside the subdir count: 100 001 of them pass no limit of 100 000.
    let mut many = vec![comment(SHA), package_json("repo/packages/lib")];
    many.extend((0..100_001).map(|index| RawEntry::Dir(format!("repo/o/{index}/").into_bytes())));
    let data = Data::new();
    assert_eq!(code_of(put(&data, None, &raw_tgz(&many), Some(&subdir))), "tarball_too_large");
    assert_nothing_written(&data);
}

/// The hostile cases of `npm_store.rs`, in a git archive, give their codes.
#[test]
fn every_tarball_rule_applies_to_git() {
    let cases: Vec<(&str, Vec<RawEntry>, &str)> = vec![
        ("dot dot", vec![file("../../x", "x")], "tarball_entry"),
        ("absolute", vec![file("/tmp/x", "x")], "tarball_entry"),
        ("inner dot dot", vec![file("package/../../x", "x")], "tarball_entry"),
        ("first part alone", vec![file("package", "x")], "tarball_entry"),
        ("hard link", vec![RawEntry::HardLink(b("package/h"), b("package/a.js"))], "tarball_entry"),
        ("char device", vec![RawEntry::CharDevice(b("package/c"))], "tarball_entry"),
        ("fifo", vec![RawEntry::Fifo(b("package/f"))], "tarball_entry"),
        ("sparse", vec![RawEntry::Sparse(b("package/s"))], "tarball_entry"),
        ("link out", vec![RawEntry::Symlink(b("package/l"), b("../../.."))], "tarball_entry"),
        ("control", vec![file("package/a\u{1}b", "x")], "tarball_entry"),
        ("long", vec![RawEntry::File(format!("package/{}", "y".repeat(1100)).into_bytes(), b("x"))], "tarball_entry"),
        ("case twins", vec![file("package/A.js", "a")], "tarball_entry"),
        (
            "link chain",
            vec![RawEntry::Symlink(b("package/r/q"), b(".")), RawEntry::Symlink(b("package/r/p"), b("q/../.."))],
            "tarball_entry",
        ),
        ("write through a link", vec![RawEntry::Symlink(b("package/lib"), b("sub")), file("package/lib/x", "x")], "tarball_entry"),
        ("non-ASCII link", vec![RawEntry::Symlink(b("package/a/p"), b("e\u{301}/../.."))], "tarball_entry"),
        ("bomb", vec![RawEntry::File(b("package/big"), vec![0_u8; 3 * 1024 * 1024])], "tarball_too_large"),
    ];
    let small = UnpackLimits { max_bytes: 2 * 1024 * 1024, max_entries: 100 };
    let sha = sha();
    let git = GitUnpack { subdir: None, sha: &sha, comment_required: true };
    for (label, hostile, code) in cases {
        let data = Data::new();
        let mut entries = vec![package_json("package"), file("package/a.js", "a")];
        entries.extend(hostile);
        let result = data.store().put_tree(None, &archive(entries), &small, &git);
        assert_eq!(code_of(result), code, "{label}");
        assert_nothing_written(&data);
    }
    for (label, bytes) in [("not gzip", b("not a gzip stream")), ("gzip, not tar", regzip_raw(&[7_u8; 1024]))] {
        let data = Data::new();
        assert_eq!(code_of(data.store().put_tree(None, &bytes, &LIMITS, &git)), "tarball_format", "{label}");
        assert_nothing_written(&data);
    }
}

fn regzip_raw(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).expect("write");
    encoder.finish().expect("finish")
}

#[test]
fn a_changed_archive_writes_nothing() {
    let first = archive(vec![package_json("lib"), file("lib/index.js", "1")]);
    let changed = archive(vec![package_json("lib"), file("lib/index.js", "2")]);
    let (_, expected) = put(&Data::new(), None, &first, None).expect("the first fetch");

    let data = Data::new();
    let store = data.store();
    let before = tree_of(&data.store_dir(""));
    assert!(matches!(put(&data, Some(&expected), &changed, None), Err(StoreError::TreeMismatch)));
    assert_eq!(tree_of(&data.store_dir("")), before);
    assert!(!store.contains_tree(&expected));

    // With the entry of the first fetch there, a changed refetch still writes nothing.
    let (entry, _) = put(&data, Some(&expected), &first, None).expect("the same tree");
    let before = tree_of(&data.store_dir(""));
    assert!(matches!(put(&data, Some(&expected), &changed, None), Err(StoreError::TreeMismatch)));
    assert_eq!(tree_of(&data.store_dir("")), before);
    assert!(tree_of(&data.store_dir("tmp")).is_empty());
    assert_eq!(fs::read_to_string(entry.join("index.js")).expect("index.js"), "1");
    assert_eq!(StoreError::TreeMismatch.to_string().split(':').next(), Some("git_integrity_mismatch"));
}

#[test]
fn the_namespaces_never_meet() {
    let data = Data::new();
    let store = data.store();
    let (tree_entry, tree) = put(&data, None, &archive(vec![package_json("lib")]), None).expect("put the tree");
    // A tarball value of the same 64 bytes names another directory, and no entry.
    let twin = Integrity::parse(&tree.to_text().replacen("ftree-sha512-", "sha512-", 1)).expect("a tarball value");
    assert_eq!(twin.hex(), tree.hex());
    assert!(!store.contains(&twin));
    assert_ne!(store.entry_dir(&twin), tree_entry);
    assert!(tree_entry.starts_with(data.store_dir("ftree-sha512")));
    assert_eq!(store.tree_entry_dir(&tree), tree_entry);
    assert!(store.contains_tree(&tree));
    assert_eq!(store.entry_of(&RowIntegrity::Tree(tree.clone())), tree_entry);
    assert!(store.contains_of(&RowIntegrity::Tree(tree.clone())));
    assert!(!store.contains_of(&RowIntegrity::Tarball(twin.clone())));

    let npm = raw_tgz(&[file("package/package.json", "{}")]);
    let tarball = Integrity::of_bytes(&npm);
    store.put(&tarball, &npm, &LIMITS).expect("put the tarball");
    assert!(store.contains_of(&RowIntegrity::Tarball(tarball.clone())));

    // A keep of the tree hex as a tarball hex keeps no tree, and the other way.
    let report = store.trim(&BTreeSet::from([tree.hex()]), &BTreeSet::from([tarball.hex()])).expect("trim");
    let removed: BTreeSet<String> = report.removed.into_iter().collect();
    assert_eq!(removed, BTreeSet::from([format!("sha512/{}", tarball.hex()), format!("ftree-sha512/{}", tree.hex())]));
    assert!(!store.contains_tree(&tree) && !store.contains(&tarball));

    let (_, tree) = put(&data, None, &archive(vec![package_json("lib")]), None).expect("put the tree again");
    store.put(&tarball, &npm, &LIMITS).expect("put the tarball again");
    let report = store.trim(&BTreeSet::new(), &BTreeSet::from([tree.hex()])).expect("trim");
    assert_eq!(report.removed, vec![format!("sha512/{}", tarball.hex())]);
    assert!(store.contains_tree(&tree));
    assert!(!store.contains(&tarball));
    assert!(tree_of(&data.store_dir("sha512")).is_empty(), "the empty parents of the tarball entry go");
}

fn lock_row(integrity: &str, git: Option<GitIdentity>) -> LockRow {
    LockRow {
        name: "lib".to_owned(),
        version: "1.0.0".to_owned(),
        integrity: integrity.to_owned(),
        resolved: String::new(),
        package: None,
        dependencies: "{}".to_owned(),
        peers: "{}".to_owned(),
        optional: false,
        os: Vec::new(),
        cpu: Vec::new(),
        libc: Vec::new(),
        git,
    }
}

#[test]
fn a_git_row_needs_a_tree_value() {
    let identity = GitIdentity::parse(&format!("github.com/acme/lib#{SHA}")).expect("identity");
    let tarball = Integrity::of_bytes(b"abc").to_sri();
    let tree = TreeIntegrity::parse(VECTOR).expect("tree");

    assert_eq!(RowIntegrity::of_row(&lock_row(VECTOR, Some(identity.clone()))).expect("a git row"), RowIntegrity::Tree(tree.clone()));
    assert_eq!(
        RowIntegrity::of_row(&lock_row(&tarball, None)).expect("a registry row"),
        RowIntegrity::Tarball(Integrity::parse(&tarball).expect("sri"))
    );
    assert_eq!(RowIntegrity::of_row(&lock_row(&tarball, Some(identity))).expect_err("a git row with a tarball value").code, "npm_metadata");
    assert_eq!(RowIntegrity::of_row(&lock_row(VECTOR, None)).expect_err("a registry row with a tree value").code, "npm_metadata");

    assert_eq!(RowIntegrity::parse(VECTOR).expect("tree"), RowIntegrity::Tree(tree));
    assert!(matches!(RowIntegrity::parse(&tarball), Ok(RowIntegrity::Tarball(_))));
    // An old binary reads a tree value with `Integrity::parse` and refuses it (R1).
    assert_eq!(Integrity::parse(VECTOR).expect_err("an old binary").code, "npm_integrity_missing");
    assert_eq!(RowIntegrity::parse("sha1-AAAA").expect_err("sha1").code, "npm_integrity_missing");

    let base64_32 = data_encoding::BASE64.encode(&[1_u8; 32]);
    for bad in [
        format!("{VECTOR} {VECTOR}"),
        format!(" {VECTOR}"),
        format!("{VECTOR} "),
        format!("{VECTOR}\n"),
        format!("{VECTOR}?opt"),
        "ftree-sha512-!!!".to_owned(),
        format!("ftree-sha512-{base64_32}"),
        "ftree-sha512-".to_owned(),
        VECTOR.trim_end_matches('=').to_owned(),
        VECTOR.replacen("ftree-sha512-", "ftree-sha256-", 1),
        VECTOR.replacen("ftree-sha512-", "FTREE-SHA512-", 1),
    ] {
        assert_eq!(TreeIntegrity::parse(&bad).expect_err(&bad).code, "npm_metadata", "{bad:?}");
    }
    for bad in [format!("{VECTOR} {VECTOR}"), "ftree-sha512-!!!".to_owned()] {
        assert_eq!(RowIntegrity::parse(&bad).expect_err(&bad).code, "npm_metadata", "{bad:?}");
    }
}

// ---- The git tree loader (Task 6) ----

const HANG_GUARD: Duration = Duration::from_secs(60);
const MAIN: &str = "1111111111111111111111111111111111111111";
const TOKEN: &str = "tree-forge-token";
const CRM_JSON: &str =
    r#"{"name":"@acme/crm","version":"1.2.3","main":"lib/index.js","dependencies":{"left-pad":"^1.0.0"},"scripts":{"prepare":"tsc"}}"#;

/// The files of a commit: paths below its top directory and their bytes.
type Files = Vec<(String, Vec<u8>)>;

fn files(list: &[(&str, &str)]) -> Files {
    list.iter().map(|(path, data)| ((*path).to_owned(), b(data))).collect()
}

/// A repo whose `main` branch (and `HEAD`) is the one commit `MAIN` with `files`.
fn one_repo(parts: &[&str], files: Vec<(String, Vec<u8>)>) -> FakeRepo {
    FakeRepo {
        parts: parts.iter().map(|part| (*part).to_owned()).collect(),
        refs: vec![("refs/heads/main".to_owned(), MAIN.to_owned())],
        peeled: Vec::new(),
        head: Some("refs/heads/main".to_owned()),
        commits: vec![FakeCommit { sha: MAIN.to_owned(), files, comment: FakeComment::Sha }],
    }
}

fn crm_files() -> Vec<(String, Vec<u8>)> {
    files(&[("package.json", CRM_JSON), ("lib/index.js", "module.exports = 1\n")])
}

/// The settings that name `fake` in `packages.gitHosts`, with its token when `token` is true.
fn settings_of(fake: &FakeForge, token: bool) -> GitSettings {
    let settings = GitSettings::new(LIMITS.max_bytes).with_host(&fake.host_item(), fake.kind().setting()).expect("the host item");
    if token { settings.with_token(&fake.host_item(), Zeroizing::new(TOKEN.to_owned())).expect("the token item") } else { settings }
}

fn work_of(fake: &FakeForge, token: bool, budget: Duration) -> GitWork {
    let forge: Arc<dyn Forge> = Arc::new(HttpForge::new(settings_of(fake, token), Arc::new(Semaphore::new(2))).expect("the forge"));
    GitWork::new(forge, budget)
}

fn spec_of(fake: &FakeForge, parts: &[&str], committish: &str) -> GitSpec {
    GitSpec::parse_top(&format!("git+http://{}/{}{committish}", fake.host_item(), parts.join("/"))).expect("the spec").expect("a git spec")
}

async fn load(work: &GitWork, spec: &GitSpec, settings: &GitSettings, store: &Store, trust: Trust) -> Result<GitTree, NpmError> {
    tokio::time::timeout(HANG_GUARD, work.tree(spec, settings, store, &LIMITS, trust)).await.expect("the tree did not end")
}

/// The hex names of the entries of `store/ftree-sha512`.
fn tree_entries(data: &Data) -> BTreeSet<String> {
    tree_of(&data.store_dir("ftree-sha512"))
        .into_iter()
        .filter_map(|path| {
            let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
            (parts.len() == 3).then(|| parts[2].to_owned())
        })
        .collect()
}

/// The codes of warnings `<code>: <text>`.
fn codes(warnings: &[String]) -> BTreeSet<String> {
    warnings.iter().map(|warning| warning.split(':').next().unwrap_or_default().to_owned()).collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[tokio::test]
async fn a_tree_of_each_form() {
    for (kind, parts) in [
        (FakeKind::GithubEnterprise, vec!["acme", "crm"]),
        (FakeKind::Gitlab, vec!["acme", "tools", "crm"]),
        (FakeKind::Gitea, vec!["acme", "crm"]),
    ] {
        let data = Data::new();
        let store = data.store();
        let fake = FakeForge::start(kind, vec![one_repo(&parts, crm_files())]).await;
        let work = work_of(&fake, false, GIT_BUDGET);
        let tree = load(&work, &spec_of(&fake, &parts, ""), &settings_of(&fake, false), &store, Trust::Trusted).await.expect("the tree");

        let identity = format!("{}/{}#{MAIN}", fake.host_item(), parts.join("/"));
        assert_eq!(tree.name.as_str(), "@acme/crm", "{kind:?}");
        assert_eq!(tree.identity.text(), identity, "{kind:?}");
        assert_eq!(tree.picked.sha.as_str(), MAIN, "{kind:?}");
        assert_eq!(tree.meta.version.as_str(), "1.2.3", "{kind:?}");
        assert_eq!(tree.meta.dependencies, BTreeMap::from([("left-pad".to_owned(), "^1.0.0".to_owned())]), "{kind:?}");
        assert_eq!(tree.meta.tarball, format!("git+https://{identity}"), "{kind:?}");
        assert_eq!(tree.meta.integrity.as_deref(), Some(tree.integrity.to_text().as_str()), "{kind:?}");
        assert_eq!(tree_entries(&data), set(&[&tree.integrity.hex()]), "{kind:?}");
        assert_eq!(tree.dir, store.tree_entry_dir(&tree.integrity), "{kind:?}");
        assert_eq!(tree_of(&tree.dir), set(&["package.json", "lib/", "lib/index.js"]), "{kind:?}");
        assert_eq!(tree.trust, Trust::Trusted, "{kind:?}");
        assert!(!tree.token, "{kind:?}: no token is set");
        assert_eq!(codes(&tree.warnings), set(&["git_prepare_skipped"]), "{kind:?}");
    }

    // A trusted fetch of a host with a token sends it; the tree says so, and holds no token text.
    let data = Data::new();
    let store = data.store();
    let fake = FakeForge::start_private(FakeKind::Gitea, vec![one_repo(&["acme", "crm"], crm_files())], TOKEN).await;
    let work = work_of(&fake, true, GIT_BUDGET);
    let tree =
        load(&work, &spec_of(&fake, &["acme", "crm"], ""), &settings_of(&fake, true), &store, Trust::Trusted).await.expect("the tree");
    assert!(tree.token);
    assert!(!format!("{tree:?}").contains(TOKEN));
}

/// A git archive holds no `node_modules` unless the repo commits it: a bundled name stays bundled only when the tree
/// holds its copy, else it resolves as a dependency. A `hasInstallScript` key of a git `package.json` is not read.
#[tokio::test]
async fn a_bundled_name_needs_its_copy_in_the_tree() {
    let json = r#"{"name":"lib","version":"1.0.0","dependencies":{"absent":"1","present":"1","@s/scoped":"1"},
        "bundleDependencies":["absent","present","@s/scoped","../evil","node_modules"],"hasInstallScript":true}"#;
    let tree_files = files(&[
        ("package.json", json),
        ("node_modules/present/package.json", r#"{"name":"present","version":"1.0.0"}"#),
        ("node_modules/@s/scoped/package.json", r#"{"name":"@s/scoped","version":"1.0.0"}"#),
        ("evil/package.json", "{}"),
        ("node_modules/node_modules/package.json", "{}"),
    ]);
    let fake = FakeForge::start(FakeKind::Gitea, vec![one_repo(&["acme", "lib"], tree_files)]).await;
    let work = work_of(&fake, false, GIT_BUDGET);
    let data = Data::new();
    let store = data.store();
    let tree =
        load(&work, &spec_of(&fake, &["acme", "lib"], ""), &settings_of(&fake, false), &store, Trust::Trusted).await.expect("the tree");
    assert_eq!(tree.meta.bundled, set(&["present", "@s/scoped"]));
    assert!(tree.meta.dependencies.contains_key("absent"), "the absent name resolves as a dependency");
    assert!(!tree.meta.has_install_script);
}

#[tokio::test]
async fn a_path_spec_loads_the_subdir() {
    let tree_files = files(&[
        ("package.json", r#"{"name":"root","version":"9.0.0"}"#),
        ("packages/lib/package.json", r#"{"name":"lib","version":"1.0.0"}"#),
    ]);
    let fake = FakeForge::start(FakeKind::Gitea, vec![one_repo(&["acme", "mono"], tree_files)]).await;
    let work = work_of(&fake, false, GIT_BUDGET);
    let data = Data::new();
    let store = data.store();
    let spec = spec_of(&fake, &["acme", "mono"], "#main::path:packages/lib");
    let tree = load(&work, &spec, &settings_of(&fake, false), &store, Trust::Trusted).await.expect("the tree");
    assert_eq!(tree.name.as_str(), "lib");
    assert_eq!(tree.identity.text(), format!("{}/acme/mono#{MAIN}::path:packages/lib", fake.host_item()));
    assert_eq!(tree_of(&tree.dir), set(&["package.json"]));
}

/// No refusal holds the token: an untrusted fetch of a host with a token, and a refused tree of a trusted one.
#[tokio::test]
async fn no_refusal_holds_the_token() {
    // The fake serves an archive by its commit: the bad repo has a commit of its own.
    let mut bad = one_repo(&["acme", "bad"], files(&[("package.json", r#"{"name":"Bad Name","version":"1.0.0"}"#)]));
    bad.refs = vec![("refs/heads/main".to_owned(), OTHER_SHA.to_owned())];
    bad.commits[0].sha = OTHER_SHA.to_owned();
    let fake = FakeForge::start_private(FakeKind::Gitea, vec![one_repo(&["acme", "crm"], crm_files()), bad], TOKEN).await;
    let work = work_of(&fake, true, GIT_BUDGET);
    let settings = settings_of(&fake, true);
    let data = Data::new();
    let store = data.store();
    let untrusted = load(&work, &spec_of(&fake, &["acme", "crm"], ""), &settings, &store, Trust::Untrusted).await.expect_err("untrusted");
    assert_eq!(untrusted.code, "git_host_unknown", "{untrusted}");
    assert!(fake.requests().is_empty(), "an untrusted fetch never reaches a host of packages.gitHosts");
    let refused = load(&work, &spec_of(&fake, &["acme", "bad"], ""), &settings, &store, Trust::Trusted).await.expect_err("bad name");
    assert_eq!(refused.code, "git_package_json", "{refused}");
    for error in [&untrusted, &refused] {
        assert!(!error.message.contains(TOKEN) && !format!("{error:?}").contains(TOKEN), "{error:?}");
    }
}

#[tokio::test]
async fn a_bad_package_json_is_git_package_json() {
    let cases: Vec<(&str, Files)> = vec![
        ("noname", files(&[("package.json", r#"{"version":"1.0.0"}"#)])),
        ("badname", files(&[("package.json", r#"{"name":"Bad Name","version":"1.0.0"}"#)])),
        ("numbername", files(&[("package.json", r#"{"name":7,"version":"1.0.0"}"#)])),
        ("noversion", files(&[("package.json", r#"{"name":"lib"}"#)])),
        ("badversion", files(&[("package.json", r#"{"name":"lib","version":"x"}"#)])),
        ("notjson", files(&[("package.json", "not json")])),
        ("notobject", files(&[("package.json", "[]")])),
        ("notop", files(&[("lib/package.json", r#"{"name":"lib","version":"1.0.0"}"#)])),
    ];
    let repos = cases.iter().map(|(repo, files)| one_repo(&["acme", repo], files.clone())).collect();
    let fake = FakeForge::start(FakeKind::Gitea, repos).await;
    let work = work_of(&fake, false, GIT_BUDGET);
    let data = Data::new();
    let store = data.store();
    for (repo, _) in &cases {
        let result = load(&work, &spec_of(&fake, &["acme", repo], ""), &settings_of(&fake, false), &store, Trust::Trusted).await;
        let error = result.expect_err(repo);
        assert_eq!(error.code, "git_package_json", "{repo}: {error}");
        assert!(error.message.contains(&format!("acme/{repo}")), "{repo}: the message names the repo: {error}");
    }
}

/// A package directory below a private parent, so a path that leaves it can name a file of the parent.
fn package_dir(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let parent = ferrobase_testlog::private_tempdir();
    fs::write(parent.path().join("outside.js"), "x").expect("outside");
    let dir = parent.path().join("pkg");
    fs::create_dir(&dir).expect("pkg");
    for (path, data) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, data).expect("file");
    }
    (parent, dir)
}

fn build(files: &[(&str, &str)], package_json: &serde_json::Value) -> Result<Vec<String>, NpmError> {
    let (_parent, dir) = package_dir(files);
    check_build(&dir, package_json)
}

#[test]
fn the_build_checks() {
    let plain = serde_json::json!({"name": "lib", "version": "1.0.0"});
    assert_eq!(build(&[], &plain).expect("plain"), Vec::<String>::new());

    for script in ["prepare", "prepack", "preinstall", "install", "postinstall"] {
        let json = serde_json::json!({"name": "lib", "version": "1.0.0", "scripts": {script: "make", "test": "x"}});
        let warnings = build(&[], &json).expect(script);
        assert_eq!(codes(&warnings), set(&["git_prepare_skipped"]), "{script}");
        assert!(warnings[0].contains(script), "{script}: {warnings:?}");
    }
    let test_only = serde_json::json!({"name": "lib", "version": "1.0.0", "scripts": {"test": "x"}});
    assert_eq!(build(&[], &test_only).expect("test only"), Vec::<String>::new());

    assert_eq!(codes(&build(&[(".gitmodules", "[submodule \"x\"]")], &plain).expect("gitmodules")), set(&["git_submodules_skipped"]));
    let lfs = "version https://git-lfs.github.com/spec/v1\noid sha256:00\nsize 1\n";
    let warnings = build(&[("assets/big.bin", lfs), ("assets/small.bin", "version 1")], &plain).expect("lfs");
    assert_eq!(codes(&warnings), set(&["git_lfs_pointer"]));
    assert!(warnings[0].contains("assets/big.bin") && !warnings[0].contains("small"), "{warnings:?}");

    let refused = |files: &[(&str, &str)], json: serde_json::Value, field: &str, path: &str| {
        let error = build(files, &json).expect_err(&json.to_string());
        assert_eq!(error.code, "git_build_needed", "{json}");
        assert!(error.message.contains(field) && error.message.contains(path), "{json}: {error}");
    };
    refused(&[], serde_json::json!({"main": "dist/index.js"}), "main", "dist/index.js");
    refused(&[], serde_json::json!({"module": "./esm/index.mjs"}), "module", "./esm/index.mjs");
    refused(&[], serde_json::json!({"browser": "dist/browser.js"}), "browser", "dist/browser.js");
    refused(&[], serde_json::json!({"main": "../outside.js"}), "main", "../outside.js");
    // An absolute path is no file of the tree, also when the tree has a file of that name.
    refused(&[("x.js", "")], serde_json::json!({"main": "/x.js"}), "main", "/x.js");
    refused(&[], serde_json::json!({"exports": {".": {"import": "./x.mjs"}}}), "exports", "./x.mjs");
    refused(&[], serde_json::json!({"exports": "./index.js"}), "exports", "./index.js");
    refused(&[("dist", "")], serde_json::json!({"exports": {".": {"node": {"require": "./dist/a.cjs"}}}}), "exports", "./dist/a.cjs");

    let found = [("dist/index.js", ""), ("lib/index.js", ""), ("lib/main.js", ""), ("x.mjs", ""), ("src/a.js", "")];
    for json in [
        serde_json::json!({"main": "dist/index.js", "module": "./x.mjs", "browser": {"./a.js": false}}),
        serde_json::json!({"main": "lib"}),
        serde_json::json!({"main": "lib/main"}),
        serde_json::json!({"main": ""}),
        serde_json::json!({"exports": {".": {"import": "./x.mjs", "default": null}, "./*": "./src/*.js", "./package.json": "./package.json"}}),
        serde_json::json!({"exports": {"./*": "./missing/*.js", "./feature/": "./missing/"}}),
    ] {
        let mut with_manifest = found.to_vec();
        with_manifest.push(("package.json", "{}"));
        let warnings = build(&with_manifest, &json).unwrap_or_else(|error| panic!("{json}: {error}"));
        assert_eq!(warnings, Vec::<String>::new(), "{json}");
    }
}

#[tokio::test]
async fn sixty_five_repos_are_too_many() {
    assert_eq!(MAX_REPOS, 64);
    let fake = FakeForge::start(FakeKind::Gitea, Vec::new()).await;
    let work = work_of(&fake, false, GIT_BUDGET);
    let settings = settings_of(&fake, false);
    let data = Data::new();
    let store = data.store();
    for index in 0..MAX_REPOS {
        let repo = format!("r{index}");
        let error = load(&work, &spec_of(&fake, &["acme", &repo], ""), &settings, &store, Trust::Trusted).await.expect_err(&repo);
        assert_eq!(error.code, "git_not_found", "{repo}: {error}");
    }
    let error = load(&work, &spec_of(&fake, &["acme", "r64"], ""), &settings, &store, Trust::Trusted).await.expect_err("the 65th");
    assert_eq!(error.code, "git_too_many", "{error}");
    assert_eq!(fake.requests().len(), MAX_REPOS, "the 65th repo gets no request");
    // A repo that was read counts once.
    let again = load(&work, &spec_of(&fake, &["acme", "r0"], "#main"), &settings, &store, Trust::Trusted).await.expect_err("again");
    assert_eq!(again.code, "git_not_found", "{again}");
}

#[tokio::test]
async fn the_budget_ends_the_git_work() {
    assert_eq!(GIT_BUDGET, Duration::from_secs(600));
    let fake = FakeForge::start(FakeKind::Gitea, vec![one_repo(&["acme", "crm"], crm_files())]).await;
    let work = work_of(&fake, false, Duration::ZERO);
    let settings = settings_of(&fake, false);
    let data = Data::new();
    let store = data.store();
    let spec = spec_of(&fake, &["acme", "crm"], "");
    // The hold keeps the refs answer pending: only the deadline ends the fetch.
    let gate = fake.hold("/acme/crm.git/info/refs");
    let error = load(&work, &spec, &settings, &store, Trust::Trusted).await.expect_err("the budget");
    assert_eq!(error.code, "git_too_large", "{error}");
    assert!(error.message.starts_with("the git fetches took longer than"), "{error}");
    let second = fake.hold("/acme/crm.git/info/refs");
    let error = load(&work, &spec, &settings, &store, Trust::Trusted).await.expect_err("the budget stays spent");
    assert_eq!(error.code, "git_too_large", "{error}");
    gate.release();
    second.release();
    assert!(tree_entries(&data).is_empty());

    // A full budget lets the same work end.
    let work = work_of(&fake, false, GIT_BUDGET);
    load(&work, &spec, &settings, &store, Trust::Trusted).await.expect("the tree");
}

#[tokio::test]
async fn a_refetch_must_give_the_first_value() {
    let fake = FakeForge::start(FakeKind::Gitea, vec![one_repo(&["acme", "crm"], crm_files())]).await;
    let work = work_of(&fake, false, GIT_BUDGET);
    let settings = settings_of(&fake, false);
    let data = Data::new();
    let store = data.store();
    let tree = load(&work, &spec_of(&fake, &["acme", "crm"], "#main"), &settings, &store, Trust::Trusted).await.expect("the tree");

    let refetch = async |work: &GitWork| {
        tokio::time::timeout(HANG_GUARD, work.refetch(&tree.identity, &tree.integrity, &settings, &store, &LIMITS, Trust::Trusted))
            .await
            .expect("the refetch did not end")
    };
    assert_eq!(refetch(&work).await.expect("the same tree"), tree.dir);

    let other = files(&[("package.json", CRM_JSON), ("lib/index.js", "module.exports = 2\n")]);
    fake.replace_archive(MAIN, git_archive_tgz("acme-crm-1111111", &other, Some(MAIN)));
    let error = refetch(&work).await.expect_err("other files");
    assert_eq!(error.code, "git_integrity_mismatch", "{error}");
    assert_eq!(tree_entries(&data), set(&[&tree.integrity.hex()]), "nothing written");
    assert!(tree_of(&data.store_dir("tmp")).is_empty(), "a directory left in store/tmp");
    assert_eq!(fs::read_to_string(tree.dir.join("lib/index.js")).expect("the first file"), "module.exports = 1\n");
    // A refetch reads the archive of the stored commit, never the refs.
    let refs = fake.requests().iter().filter(|request| request.path.ends_with("/info/refs")).count();
    assert_eq!(refs, 1);
}

fn identity(repo: &str) -> GitIdentity {
    GitIdentity::parse(&format!("github.com/acme/{repo}#{MAIN}")).expect("identity")
}

/// A lock row of `name` 1.0.0: from git when `git` is given, the root of a package when `package` is given, with a
/// dependency edge to each of `deps` (a name and, for a git row, its repo).
fn graph_row(name: &str, git: Option<&str>, package: Option<&str>, deps: &[(&str, Option<&str>)]) -> LockRow {
    let edges: Vec<String> = deps
        .iter()
        .map(|(dep, repo)| match repo {
            Some(repo) => format!(r#""{dep}":{{"range":"github:acme/{repo}","to":"1.0.0","git":"{}"}}"#, identity(repo).text()),
            None => format!(r#""{dep}":{{"range":"^1.0.0","to":"1.0.0"}}"#),
        })
        .collect();
    LockRow {
        name: name.to_owned(),
        package: package.map(str::to_owned),
        dependencies: format!("{{{}}}", edges.join(",")),
        git: git.map(identity),
        ..lock_row("", None)
    }
}

#[test]
fn trust_follows_git_rows_from_an_operator_git_root() {
    let rows = vec![
        graph_row("crm", Some("crm"), Some("crm"), &[("b", Some("b")), ("c", None)]),
        graph_row("b", Some("b"), None, &[("c", None), ("f", Some("f"))]),
        graph_row("f", Some("f"), None, &[]),
        graph_row("c", None, None, &[("d", Some("d"))]),
        graph_row("d", Some("d"), None, &[]),
        graph_row("reg", None, Some("reg"), &[("e", Some("e"))]),
        graph_row("e", Some("e"), None, &[]),
    ];
    let expected: BTreeSet<RowId> = [&rows[0], &rows[1], &rows[2]].into_iter().map(row_id).collect();
    assert_eq!(git_trust(&rows, &BTreeSet::from(["crm".to_owned()])), expected);
    // The root of a git package that is not recorded as trusted starts no path (fail closed).
    assert_eq!(git_trust(&rows, &BTreeSet::new()), BTreeSet::new());
}
