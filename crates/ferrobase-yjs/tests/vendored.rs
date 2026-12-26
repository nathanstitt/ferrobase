//! The vendored `y-octo` and `y-octo-core` are the copies that their `VENDORED.md` record: the crates.io packages
//! plus only the recorded local changes, patches (a), (b) and (e). A local edit cannot go in unseen. Each check runs over
//! both copies. The table of each `VENDORED.md` holds the SHA-256 of each file of the copy as it is (patched);
//! `LOCAL-CHANGES.patch` applied in reverse gives the package (its hash is `UPSTREAM_HASH`), and the patch file has
//! the hash that `VENDORED.md` records.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The file that records a copy. It is not in the table or in the hash.
const RECORD: &str = "VENDORED.md";

/// The diff of the recorded local changes, from the package to the copy. It is not in the table or in the hash.
const PATCH: &str = "LOCAL-CHANGES.patch";

/// The text of each marker of a local change: `ferrobase patch (a)`, `ferrobase patch (b)` or `ferrobase patch (e)`.
const MARK: &str = "ferrobase patch (";

/// The copies: the directory below `vendor/`, the patches that it may hold, and the hash of the package (the hash of
/// [`hash`] over the untouched extraction of its `.crate` file, computed when the copy was made; also in its
/// `VENDORED.md`, line `upstream:`).
const COPIES: [(&str, &[char], &str); 2] = [
    ("y-octo", &['a', 'b', 'e'], "8e162edb3121b55217a0c1183757620539b2b3be22cf8159b40d4096984b0cc7"),
    ("y-octo-core", &['a'], "00bbe55c73329a059324fa7d1a85bb036d24d3bd7054c56957fdee4fd97ebf0f"),
];

fn copy_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor").join(name)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Each file below `dir`, as a path from `root` with `/` between the parts. A symbolic link or another kind of
/// entry fails: the copy holds only directories and files.
fn files(root: &Path, dir: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let entry = entry.unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        let kind = entry.file_type().unwrap_or_else(|e| panic!("{}: {e}", entry.path().display()));
        let path = entry.path();
        if kind.is_dir() {
            files(root, &path, found);
        } else if kind.is_file() {
            let relative = path.strip_prefix(root).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let parts: Vec<String> = relative.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
            found.push(parts.join("/"));
        } else {
            panic!("{}: not a file or a directory", path.display());
        }
    }
}

/// The SHA-256 in hex of each file of `root` but [`RECORD`] and [`PATCH`], by its path.
fn listing(root: &Path) -> BTreeMap<String, String> {
    let mut found = Vec::new();
    files(root, root, &mut found);
    found
        .into_iter()
        .filter(|path| path != RECORD && path != PATCH)
        .map(|path| {
            let bytes = std::fs::read(root.join(&path)).unwrap_or_else(|e| panic!("{path}: {e}"));
            let hash = hex(&Sha256::digest(&bytes));
            (path, hash)
        })
        .collect()
}

/// The hash of a copy: SHA-256 over, for each file of [`listing`], sorted by its path as bytes, the path and a line
/// end, then the SHA-256 of its bytes in hex and a line end (the scheme of `vendor/oxc_react_compiler/VENDORED.md`).
fn hash(root: &Path) -> String {
    let mut list = Sha256::new();
    for (path, file_hash) in listing(root) {
        list.update(format!("{path}\n{file_hash}\n"));
    }
    hex(&list.finalize())
}

/// The rows `| <path> | <hash> |` of the table of `VENDORED.md`: the path, and the hash of 64 hex digits.
fn recorded(record: &str) -> BTreeMap<String, String> {
    let mut rows = BTreeMap::new();
    for line in record.lines() {
        let cells: Vec<&str> = line.trim().trim_matches('|').split('|').map(str::trim).collect();
        if let [path, hash] = cells[..]
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let path = path.trim_matches('`');
            assert!(rows.insert(path.to_string(), hash.to_string()).is_none(), "{path} is listed two times");
        }
    }
    rows
}

/// The value of the one line `<key>: <value>` of `record`.
fn recorded_line<'a>(record: &'a str, key: &str) -> &'a str {
    let values: Vec<&str> = record.lines().filter_map(|line| line.strip_prefix(key)).collect();
    assert_eq!(values.len(), 1, "VENDORED.md must have one line `{key}<hex>`");
    values[0]
}

/// V1: each file of each copy, as it is in `vendor/` (patched), has the hash of the table of its `VENDORED.md`; a
/// file that the table does not list, and a listed file that is not there, fail.
#[test]
fn vendored_copy_is_the_recorded_copy() {
    for (name, _, _) in COPIES {
        let root = copy_dir(name);
        let rows = recorded(&read_text(&root.join(RECORD)));
        assert!(!rows.is_empty(), "the table of vendor/{name}/VENDORED.md lists no file");
        let found = listing(&root);
        for (path, hash) in &found {
            let listed = rows.get(path).unwrap_or_else(|| panic!("vendor/{name}/{path} is not in the table of VENDORED.md"));
            assert_eq!(
                listed, hash,
                "vendor/{name}/{path} differs from the copy that VENDORED.md records. Do not edit the copy: a local change \
                 is listed in VENDORED.md and in LOCAL-CHANGES.patch"
            );
        }
        for path in rows.keys() {
            assert!(found.contains_key(path), "vendor/{name}/{path} is in the table of VENDORED.md but is not a file");
        }
    }
}

/// Copies each file of `from` to `to`.
fn copy(from: &Path, to: &Path) {
    let mut found = Vec::new();
    files(from, from, &mut found);
    for path in found {
        let target = to.join(&path);
        std::fs::create_dir_all(target.parent().unwrap_or(to)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::copy(from.join(&path), &target).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}

/// One hunk of a unified diff: where it starts in the new file (from 1), its lines in the old file and in the new
/// file. An empty line of the hunk is a context line of an empty line (as `git apply` and `patch` read it).
struct Hunk {
    new_start: usize,
    old: Vec<String>,
    new: Vec<String>,
}

/// The hunks of each file of the unified diff `patch`, by the file's path after `+++ b/`.
fn hunks(patch: &str) -> Vec<(String, Vec<Hunk>)> {
    let mut files: Vec<(String, Vec<Hunk>)> = Vec::new();
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            files.push((path.to_string(), Vec::new()));
        } else if line.starts_with("--- ") || line.starts_with("diff ") || line.starts_with("index ") {
        } else if let Some(range) = line.strip_prefix("@@ ") {
            let new = range.split(' ').nth(1).and_then(|r| r.strip_prefix('+')).unwrap_or_else(|| panic!("{line}"));
            let new_start = new.split(',').next().and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{line}"));
            let (_, list) = files.last_mut().unwrap_or_else(|| panic!("a hunk before a file: {line}"));
            list.push(Hunk { new_start, old: Vec::new(), new: Vec::new() });
        } else {
            let hunk = files.last_mut().and_then(|(_, list)| list.last_mut()).unwrap_or_else(|| panic!("a line before a hunk: {line}"));
            match line.split_at(line.len().min(1)) {
                ("+", text) => hunk.new.push(text.to_string()),
                ("-", text) => hunk.old.push(text.to_string()),
                (" " | "", text) => {
                    hunk.old.push(text.to_string());
                    hunk.new.push(text.to_string());
                }
                _ => panic!("not a line of a hunk: {line}"),
            }
        }
    }
    files
}

/// `text` with `list` applied in reverse: each hunk's new lines must be at its place, and become its old lines.
fn reverse_text(path: &str, text: &str, list: &[Hunk]) -> String {
    let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
    // From the last hunk, so that the places of the earlier hunks stay.
    for hunk in list.iter().rev() {
        let at = hunk.new_start - 1;
        assert_eq!(lines.get(at..at + hunk.new.len()), Some(&hunk.new[..]), "{path}: a hunk at line {} does not match", hunk.new_start);
        lines.splice(at..at + hunk.new.len(), hunk.old.iter().cloned());
    }
    lines.join("\n")
}

/// Applies `patch` in reverse to the files below `root`.
fn reverse(root: &Path, patch: &str) {
    for (path, list) in hunks(patch) {
        let file = root.join(&path);
        let text = read_text(&file);
        std::fs::write(&file, reverse_text(&path, &text, &list)).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}

/// V2: each copy is the crates.io package after the recorded local changes: with its patch file applied in reverse
/// (in a temp copy), it has the hash of the untouched extraction of the `.crate` file. No network is used.
#[test]
fn the_copy_is_upstream_after_the_patch_file_is_reversed() {
    for (name, _, upstream) in COPIES {
        let record = read_text(&copy_dir(name).join(RECORD));
        assert_eq!(recorded_line(&record, "upstream: "), upstream, "vendor/{name}/VENDORED.md records another upstream hash");
        let dir = ferrobase_testlog::private_tempdir();
        let work = dir.path().to_path_buf();
        copy(&copy_dir(name), &work);
        let patch = read_text(&work.join(PATCH));
        reverse(&work, &patch);
        assert_eq!(hash(&work), upstream, "vendor/{name} with LOCAL-CHANGES.patch reversed is not the package");
    }
}

/// V3: each line that the local changes add carries the marker of an approved patch of its copy ((a), (b) and (e) in
/// `y-octo`, (a) in `y-octo-core`), and no other marker; the copy holds no marker outside the added lines; and the
/// patch file is the one whose hash `VENDORED.md` records, so a change (c) or (d) cannot come in without a changed
/// patch file, a new hash and a new test.
#[test]
fn each_added_line_of_the_local_change_is_marked() {
    for (name, allowed, _) in COPIES {
        let root = copy_dir(name);
        let patch = read_text(&root.join(PATCH));
        let record = read_text(&root.join(RECORD));
        assert_eq!(
            hex(&Sha256::digest(patch.as_bytes())),
            recorded_line(&record, "patch: "),
            "vendor/{name}/LOCAL-CHANGES.patch is not the patch that VENDORED.md records"
        );

        let added: Vec<&str> = patch.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).collect();
        assert!(!added.is_empty(), "vendor/{name}/LOCAL-CHANGES.patch adds no line");
        for line in &added {
            let marks: Vec<&str> = line.split(MARK).skip(1).collect();
            assert!(!marks.is_empty(), "vendor/{name}: an added line has no marker: {line}");
            for mark in marks {
                let patch_letter = mark.chars().next().unwrap_or(' ');
                assert!(allowed.contains(&patch_letter) && mark[1..].starts_with(')'), "vendor/{name}: not an approved marker: {line}");
            }
        }

        let in_copy: usize = listing(&root)
            .keys()
            .map(|path| {
                let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
                String::from_utf8_lossy(&bytes).lines().filter(|line| line.contains(MARK)).count()
            })
            .sum();
        assert_eq!(in_copy, added.len(), "vendor/{name}: a marker is on a line that LOCAL-CHANGES.patch does not add");
    }
}

/// V4: a changed byte, an added file and a deleted file each change the hash and the listing of a copy, so V1 and
/// V2 can fail. `VENDORED.md` and `LOCAL-CHANGES.patch` are not in them.
#[test]
fn a_changed_added_or_deleted_file_changes_the_hash() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().to_path_buf();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(&root)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
    };
    write("Cargo.toml", "w\n");
    write("src/lib.rs", "a\n");
    write(RECORD, "patch: x\n");
    write(PATCH, "p\n");
    let first = hash(&root);
    let first_listing = listing(&root);
    // The same list as the shell command of VENDORED.md: each path, then the hash of its bytes.
    let expected =
        hex(&Sha256::digest(format!("Cargo.toml\n{}\nsrc/lib.rs\n{}\n", hex(&Sha256::digest(b"w\n")), hex(&Sha256::digest(b"a\n")))));
    assert_eq!(first, expected);

    // VENDORED.md and the patch file are not in the hash.
    write(RECORD, "patch: y\n");
    write(PATCH, "q\n");
    assert_eq!(hash(&root), first);

    // A changed byte.
    write("src/lib.rs", "b\n");
    assert_ne!(hash(&root), first);
    assert_ne!(listing(&root), first_listing);
    write("src/lib.rs", "a\n");
    assert_eq!(hash(&root), first);

    // An added file, also an empty one and a hidden one.
    write("src/new.rs", "");
    assert_ne!(hash(&root), first);
    assert_ne!(listing(&root), first_listing);
    std::fs::remove_file(root.join("src/new.rs")).unwrap_or_else(|e| panic!("{e}"));
    write(".hidden", "");
    assert_ne!(hash(&root), first);
    std::fs::remove_file(root.join(".hidden")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hash(&root), first);

    // A deleted file.
    std::fs::remove_file(root.join("src/lib.rs")).unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(hash(&root), first);
    assert_ne!(listing(&root), first_listing);
}

/// The reverse of a patch gives the old text back, and a hunk that is not at its place fails.
#[test]
fn a_patch_in_reverse_gives_the_old_text() {
    let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,4 @@\n a\n-b\n+B\n+C\n c\n";
    let list = hunks(patch);
    let (_, hunks_of_f) = list.iter().find(|(path, _)| path == "f").unwrap_or_else(|| panic!("no hunk of f"));
    assert_eq!(reverse_text("f", "a\nB\nC\nc\n", hunks_of_f), "a\nb\nc\n");
    let moved = std::panic::catch_unwind(|| reverse_text("f", "x\na\nB\nC\nc\n", hunks_of_f));
    assert!(moved.is_err(), "a hunk that is not at its place must fail");
}
