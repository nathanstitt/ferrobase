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
    found.retain(|path| path != RECORD);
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
