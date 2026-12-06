//! The vendored compiler (`vendor/oxc_react_compiler`) is the copy that its `VENDORED.md` records: a local edit
//! cannot go in unseen. The hash is the one that `VENDORED.md` states, with the command that makes it.
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn vendored() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/oxc_react_compiler")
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

/// The hash of `VENDORED.md` ("The hash"): SHA-256 over, for each file but `VENDORED.md`, sorted by its path as
/// bytes, the path and a line end, then the SHA-256 of its bytes in hex and a line end.
fn hash(root: &Path) -> String {
    let mut found = Vec::new();
    files(root, root, &mut found);
    found.retain(|path| path != "VENDORED.md");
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
    let root = vendored();
    let record = std::fs::read_to_string(root.join("VENDORED.md")).unwrap_or_else(|e| panic!("VENDORED.md: {e}"));
    let recorded: Vec<&str> = record.lines().filter_map(|line| line.strip_prefix("hash: ")).collect();
    assert_eq!(recorded.len(), 1, "VENDORED.md must have one line `hash: <hex>`");
    assert_eq!(
        hash(&root),
        recorded[0],
        "vendor/oxc_react_compiler differs from the copy that VENDORED.md records. Do not edit the copy: a local \
         change is a commit of its own, listed in VENDORED.md with its reason and the new hash"
    );
}

#[test]
fn a_changed_byte_changes_the_hash() {
    let root = std::env::temp_dir().join(format!("ferrobase-vendored-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(root.join("src/lib.rs"), "a\n").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(root.join("VENDORED.md"), "hash: x\n").unwrap_or_else(|e| panic!("{e}"));
    let first = hash(&root);
    // The same list as the shell command of VENDORED.md: the path, then the hash of the bytes "a\n".
    let expected = hex(&Sha256::digest(format!("src/lib.rs\n{}\n", hex(&Sha256::digest(b"a\n")))));
    assert_eq!(first, expected);
    // VENDORED.md is not in the hash; a changed byte or a new file is.
    std::fs::write(root.join("VENDORED.md"), "hash: y\n").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hash(&root), first);
    std::fs::write(root.join("src/lib.rs"), "b\n").unwrap_or_else(|e| panic!("{e}"));
    let changed = hash(&root);
    assert_ne!(changed, first);
    std::fs::write(root.join("src/new.rs"), "").unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(hash(&root), changed);
    let _ = std::fs::remove_dir_all(&root);
}
