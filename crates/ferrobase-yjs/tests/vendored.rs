//! The vendored `yrs` is the crates.io package that `vendor/yrs/VENDORED.md` records, plus only the recorded local
//! changes: a local edit cannot go in unseen. The table of `VENDORED.md` holds the SHA-256 of each file of the
//! package (made from the `.crate` file). A file that a local change touches has that hash after
//! `LOCAL-CHANGES.patch` is applied in reverse; the patch file has the hash that `VENDORED.md` records.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The file that records the copy. The table does not list it.
const RECORD: &str = "VENDORED.md";

/// The diff of the recorded local changes, from the package to the copy. The table does not list it.
const PATCH: &str = "LOCAL-CHANGES.patch";

/// The mark at the end of each line that a local change adds.
const MARK: &str = "ferrobase: local change, see VENDORED.md";

fn copy_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/yrs")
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

/// One hunk of a unified diff: where it starts in the new file (from 1), its lines in the old file and in the new
/// file. An empty line of the hunk is a context line of an empty line (as `git apply` and `patch` read it).
struct Hunk {
    new_start: usize,
    old: Vec<String>,
    new: Vec<String>,
}

/// The hunks of each file of the unified diff `patch`, by the file's path after `+++ b/`.
fn hunks(patch: &str) -> BTreeMap<String, Vec<Hunk>> {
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
    let mut by_path = BTreeMap::new();
    for (path, list) in files {
        assert!(by_path.insert(path.clone(), list).is_none(), "{path} is two times in the patch");
    }
    by_path
}

/// `text` with `list` applied in reverse: each hunk's new lines must be at its place, and become its old lines.
fn reverse(path: &str, text: &str, list: &[Hunk]) -> String {
    let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
    // From the last hunk, so that the places of the earlier hunks stay.
    for hunk in list.iter().rev() {
        let at = hunk.new_start - 1;
        assert_eq!(lines.get(at..at + hunk.new.len()), Some(&hunk.new[..]), "{path}: a hunk at line {} does not match", hunk.new_start);
        lines.splice(at..at + hunk.new.len(), hunk.old.iter().cloned());
    }
    lines.join("\n")
}

/// V1: each file of the copy is the file of the package, after the recorded local changes are reversed; no file is
/// more or less; the patch file is the recorded one.
#[test]
fn the_copy_is_the_crates_io_package() {
    let root = copy_dir();
    let record = read_text(&root.join(RECORD));
    let rows = recorded(&record);
    assert!(!rows.is_empty(), "the table of VENDORED.md lists no file");

    let patch = read_text(&root.join(PATCH));
    let recorded_patch: Vec<&str> = record.lines().filter_map(|line| line.strip_prefix("patch: ")).collect();
    assert_eq!(recorded_patch.len(), 1, "VENDORED.md must have one line `patch: <hex>`");
    assert_eq!(hex(&Sha256::digest(patch.as_bytes())), recorded_patch[0], "LOCAL-CHANGES.patch is not the patch that VENDORED.md records");
    let changes = hunks(&patch);
    for path in changes.keys() {
        assert!(rows.contains_key(path), "the patch changes {path}, which the table does not list");
    }

    for (path, hash) in &rows {
        let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path} is listed but is not a file: {e}"));
        let package = match changes.get(path) {
            Some(list) => {
                let text = String::from_utf8(bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
                reverse(path, &text, list).into_bytes()
            }
            None => bytes,
        };
        assert_eq!(
            &hex(&Sha256::digest(&package)),
            hash,
            "{path} differs from the package that VENDORED.md records (after LOCAL-CHANGES.patch in reverse). Do \
             not edit the copy: a local change is listed in VENDORED.md and in LOCAL-CHANGES.patch"
        );
    }

    let mut found = Vec::new();
    files(&root, &root, &mut found);
    let found: BTreeSet<String> = found.into_iter().filter(|path| path != RECORD && path != PATCH).collect();
    let listed: BTreeSet<String> = rows.keys().cloned().collect();
    assert_eq!(found, listed, "the files of vendor/yrs are not the files that VENDORED.md lists");
}

/// Each line that the local changes add carries the mark, so that a reader of the code sees it.
#[test]
fn each_added_line_of_the_local_changes_is_marked() {
    let patch = read_text(&copy_dir().join(PATCH));
    let added: Vec<&str> = patch.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).collect();
    assert!(!added.is_empty(), "LOCAL-CHANGES.patch adds no line");
    for line in added {
        assert!(line.contains(MARK), "{line}");
    }
}

/// The reverse of a patch gives the old text back, and a hunk that is not at its place fails.
#[test]
fn a_patch_in_reverse_gives_the_old_text() {
    let patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,4 @@\n a\n-b\n+B\n+C\n c\n";
    let list = hunks(patch);
    let hunks_of_f = list.get("f").unwrap_or_else(|| panic!("no hunk of f"));
    assert_eq!(reverse("f", "a\nB\nC\nc\n", hunks_of_f), "a\nb\nc\n");
    let moved = std::panic::catch_unwind(|| reverse("f", "x\na\nB\nC\nc\n", hunks_of_f));
    assert!(moved.is_err(), "a hunk that is not at its place must fail");
}
