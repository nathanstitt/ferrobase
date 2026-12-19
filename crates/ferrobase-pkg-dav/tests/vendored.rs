//! The vendored `quick-xml` is the copy that `vendor/quick-xml/VENDORED.md` records: a local edit cannot go in
//! unseen. Each file of the copy but `VENDORED.md` has the hash of its row in the table of `VENDORED.md`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The file that records the copy. It is the one file of the copy that the table does not list.
const RECORD: &str = "VENDORED.md";

fn copy_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/quick-xml")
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

#[test]
fn the_quick_xml_copy_is_the_crate() {
    let root = copy_dir();
    let record = std::fs::read_to_string(root.join(RECORD)).unwrap_or_else(|e| panic!("{RECORD}: {e}"));
    let rows = recorded(&record);
    assert!(!rows.is_empty(), "the table of VENDORED.md lists no file");
    for (path, hash) in &rows {
        let bytes = std::fs::read(root.join(path)).unwrap_or_else(|e| panic!("{path} is listed but is not a file: {e}"));
        assert_eq!(&hex(&Sha256::digest(&bytes)), hash, "{path} differs from the copy that VENDORED.md records");
    }
    let mut found = Vec::new();
    files(&root, &root, &mut found);
    found.retain(|path| path != RECORD);
    for path in found {
        assert!(rows.contains_key(&path), "{path} is in the copy but VENDORED.md does not list it");
    }
}
