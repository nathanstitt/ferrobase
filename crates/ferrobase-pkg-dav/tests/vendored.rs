//! The vendored `quick-xml` and `calcard` are the copies that their `VENDORED.md` files record: a local edit cannot go
//! in unseen. Each file of a copy but `VENDORED.md` has the hash of its row in the table of `VENDORED.md`, and each
//! row names a file of the copy.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The file that records a copy. It is the one file of the copy that the table does not list.
const RECORD: &str = "VENDORED.md";

/// The directory of the copy `name` below `vendor/`.
fn copy_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor").join(name)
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

/// The table of `VENDORED.md` of the copy `root`, and the paths of the files of the copy but `VENDORED.md`. A
/// missing `VENDORED.md` gives an empty table.
fn table_and_files(root: &Path) -> (BTreeMap<String, String>, BTreeSet<String>) {
    let record = std::fs::read_to_string(root.join(RECORD)).unwrap_or_default();
    let mut found = Vec::new();
    files(root, root, &mut found);
    let found = found.into_iter().filter(|path| path != RECORD).collect();
    (recorded(&record), found)
}

/// Each file of the copy `root` has the hash of its row, and the rows name exactly the files of the copy.
fn assert_copy_is_recorded(root: &Path) {
    let (rows, found) = table_and_files(root);
    assert!(!rows.is_empty(), "the table of {}/VENDORED.md lists no file", root.display());
    for (path, hash) in &rows {
        let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path} is listed but is not a file: {e}"));
        assert_eq!(&hex(&Sha256::digest(&bytes)), hash, "{path} differs from the copy that VENDORED.md records");
    }
    let listed: BTreeSet<String> = rows.keys().cloned().collect();
    assert_eq!(listed, found, "the rows of VENDORED.md and the files of the copy differ");
}

#[test]
fn the_quick_xml_copy_is_the_crate() {
    assert_copy_is_recorded(&copy_dir("quick-xml"));
}

/// Q2: the copy of `calcard` 0.3.14 is the published crate but `resources/` (owner answer 1 of 2026-12-21).
#[test]
fn the_calcard_copy_is_the_crate() {
    let root = copy_dir("calcard");
    assert_copy_is_recorded(&root);
    let (rows, found) = table_and_files(&root);
    let from_resources: Vec<&String> = rows.keys().chain(found.iter()).filter(|path| path.starts_with("resources/")).collect();
    assert!(from_resources.is_empty(), "a file of resources/ is in the copy or the table: {from_resources:?}");
}
