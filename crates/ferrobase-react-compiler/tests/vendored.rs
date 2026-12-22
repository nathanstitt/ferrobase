//! The vendored compiler is the copy that `vendor/oxc_react_compiler/VENDORED.md` records: a local edit cannot go
//! in unseen. The hash covers all of `vendor/` but `VENDORED.md`: the crate, and the workspace files beside it
//! (`vendor/Cargo.toml` sets the dependency features and `rust-version` of the crate, `vendor/.rustfmt.toml` keeps
//! rustfmt off the copy). The hash is the one that `VENDORED.md` states, with the command that makes it.
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The file that records the copy. It is the one file of `vendor/` that is not in the hash.
const RECORD: &str = "oxc_react_compiler/VENDORED.md";

fn vendor() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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

/// The hash of `VENDORED.md` ("The hash"): SHA-256 over, for each file of `root` but [`RECORD`], sorted by its
/// path as bytes, the path and a line end, then the SHA-256 of its bytes in hex and a line end.
fn hash(root: &Path) -> String {
    let mut found = Vec::new();
    files(root, root, &mut found);
    // `vendor/quick-xml/` and `vendor/yrs/` are other copies, each with its own record and test
    // (`crates/ferrobase-pkg-dav/tests/vendored.rs`, `crates/ferrobase-yjs/tests/vendored.rs`).
    found.retain(|path| path != RECORD && !path.starts_with("quick-xml/") && !path.starts_with("yrs/"));
    found.sort();
    let mut list = Sha256::new();
    for path in &found {
        let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        list.update(format!("{path}\n{}\n", hex(&Sha256::digest(&bytes))));
    }
    hex(&list.finalize())
}

#[test]
fn vendored_copy_is_the_recorded_copy() {
    let root = vendor();
    let record = std::fs::read_to_string(root.join(RECORD)).unwrap_or_else(|e| panic!("{RECORD}: {e}"));
    let recorded: Vec<&str> = record.lines().filter_map(|line| line.strip_prefix("hash: ")).collect();
    assert_eq!(recorded.len(), 1, "VENDORED.md must have one line `hash: <hex>`");
    assert_eq!(
        hash(&root),
        recorded[0],
        "vendor/ differs from the copy that vendor/oxc_react_compiler/VENDORED.md records. Do not edit the copy: a \
         local change is a commit of its own, listed in VENDORED.md with its reason and the new hash"
    );
    // The crate reads its constant from the same line of VENDORED.md (a cache key of the build holds it).
    assert_eq!(ferrobase_react_compiler::VENDORED_HASH, recorded[0]);
}

#[test]
fn a_changed_added_or_deleted_file_changes_the_hash() {
    let root = std::env::temp_dir().join(format!("ferrobase-vendored-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(&root)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
    };
    write("Cargo.toml", "w\n");
    write("oxc_react_compiler/src/lib.rs", "a\n");
    write(RECORD, "hash: x\n");
    let first = hash(&root);
    // The same list as the shell command of VENDORED.md: each path, then the hash of its bytes.
    let expected = hex(&Sha256::digest(format!(
        "Cargo.toml\n{}\noxc_react_compiler/src/lib.rs\n{}\n",
        hex(&Sha256::digest(b"w\n")),
        hex(&Sha256::digest(b"a\n"))
    )));
    assert_eq!(first, expected);

    // VENDORED.md is not in the hash.
    write(RECORD, "hash: y\n");
    assert_eq!(hash(&root), first);

    // A changed byte, in the crate and in the workspace file beside it.
    write("oxc_react_compiler/src/lib.rs", "b\n");
    let changed = hash(&root);
    assert_ne!(changed, first);
    write("oxc_react_compiler/src/lib.rs", "a\n");
    assert_eq!(hash(&root), first);
    write("Cargo.toml", "v\n");
    assert_ne!(hash(&root), first);
    write("Cargo.toml", "w\n");

    // An added file, also an empty one and a hidden one.
    write("oxc_react_compiler/src/new.rs", "");
    assert_ne!(hash(&root), first);
    std::fs::remove_file(root.join("oxc_react_compiler/src/new.rs")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hash(&root), first);
    write(".rustfmt.toml", "");
    let with_config = hash(&root);
    assert_ne!(with_config, first);

    // A deleted file.
    std::fs::remove_file(root.join("oxc_react_compiler/src/lib.rs")).unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(hash(&root), with_config);
    let _ = std::fs::remove_dir_all(&root);
}

/// The patch file of the two recorded local changes (`VENDORED.md`, "Local changes"), from `vendor/`.
const PATCH: &str = "oxc_react_compiler/LOCAL-CHANGES.patch";

/// The hash ("The hash" of `VENDORED.md`) of `vendor/` as it was copied from the tag, before the local changes: the
/// value that `VENDORED.md` recorded for the exact copy.
const UPSTREAM_HASH: &str = "faea1fdfee40aec2eb728f80c00450c7cdcbc7175ebf00cefbacb5f206386dad";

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

/// Applies `patch` in reverse to the files below `root`: each hunk's new lines must be at its place, and become its
/// old lines.
fn reverse(root: &Path, patch: &str) {
    for (path, list) in hunks(patch) {
        let file = root.join(&path);
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
        // From the last hunk, so that the places of the earlier hunks stay.
        for hunk in list.iter().rev() {
            let at = hunk.new_start - 1;
            assert_eq!(lines.get(at..at + hunk.new.len()), Some(&hunk.new[..]), "{path}: a hunk at line {} does not match", hunk.new_start);
            lines.splice(at..at + hunk.new.len(), hunk.old.iter().cloned());
        }
        std::fs::write(&file, lines.join("\n")).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}

/// The copy is the upstream tag after the two recorded local changes: with their patch file applied in reverse and the
/// patch file removed, `vendor/` has the hash of the exact copy of the tag. No network is used.
#[test]
fn the_copy_is_upstream_after_the_patch_file_is_reversed() {
    let work = std::env::temp_dir().join(format!("ferrobase-vendored-upstream-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    copy(&vendor(), &work);
    let patch = std::fs::read_to_string(work.join(PATCH)).unwrap_or_else(|e| panic!("{PATCH}: {e}"));
    reverse(&work.join("oxc_react_compiler"), &patch);
    std::fs::remove_file(work.join(PATCH)).unwrap_or_else(|e| panic!("{e}"));
    let upstream = hash(&work);
    let _ = std::fs::remove_dir_all(&work);
    assert_eq!(upstream, UPSTREAM_HASH, "vendor/ with LOCAL-CHANGES.patch reversed is not the copy of the tag");
}

/// Each line that the local changes add carries the mark that names it, so that a reader of the code sees it.
#[test]
fn each_added_line_of_the_local_change_is_marked() {
    let patch = std::fs::read_to_string(vendor().join(PATCH)).unwrap_or_else(|e| panic!("{PATCH}: {e}"));
    let added: Vec<&str> = patch.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).collect();
    assert!(!added.is_empty());
    for line in added {
        assert!(line.contains("// ferrobase: local change, see VENDORED.md"), "{line}");
    }
}
