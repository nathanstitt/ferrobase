//! `WRAPPER_VERSION` follows the source of this crate. A cache key of the build holds the version: when the
//! crate's own code around the compiler changes, its result for a file can change while the compiler's version
//! stays, so the version must change too, or a cache gives the old result.
//!
//! The test records the hash of the crate's source for each version. When the source changes, the test fails
//! until `WRAPPER_VERSION` is raised and the new hash is recorded for it.
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Each version of the wrapper and the hash of its source ([`hash`]), oldest first. Add a line for each new
/// version; do not change a line.
const RECORDED: &[(u32, &str)] = &[
    (1, "0259e184cdc3cc79d92c84a4411853b3b7b25b9312f6c2db50954da31b999a3d"),
    (2, "ace58dd1cd23e45ec840515e9612f6379a1b07091df8566dbf7e20f2a6a974b7"),
    // 3: the safe range reads the real counters of the compiler before and after each compile (`bounds.rs`); the
    // budget of source bytes is removed.
    (3, "5c2216a82ededb410c7c5551936bee79c1d747d8170207c29a7934d064a79fb0"),
    // 4: a file-level opt-out is not given to the compiler; the corpus example and its dev-dependencies.
    (4, "2364103552ac0faaa73c82978bcb730667141b55fcbdcb4fca9fcb6722eb6fa8"),
    // 5: a function whose catch parameter a nested function uses is not given to the compiler (`catch_capture.rs`).
    (5, "2ad6bb40d5cfc2463d11e6c18052a308b0c6ddf93c389e812cb36d71360b72d5"),
    // 6: a function whose own body uses a catch parameter is not given to the compiler either.
    (6, "253a6d96100a1bd53270e973ac49bc2debabdfc31b4eccf62ea38682e6417c0c"),
    // 7: one catch rule: a catch parameter used at any depth in a component or hook.
    (7, "c37a76ee063d58d5a3dddbc589a204c7f1f96c456f589f6614be19fe10595162"),
    // 8: the feature `test-support` (the compile with the catch rule off, for a test); the module doc of the rule.
    (8, "068e91aa7f6b71a57c035d6b964699c775542c3102c92c45cbb1b488d1e36fc5"),
    // 9: the doc of `Options::jsx_in_js` (both builds read JSX in `.js`).
    (9, "66ceb499775f87dda341dc5e3b4c54ca26d14953a5803e041fdadf91a86a42d8"),
    // 10: the docs of slow compiles after the second local change of the vendored copy.
    (10, "af7f694307b9926872690438d2327b5e5d77b605fe837afecca48ead85c7fa53"),
    // 11: docs: the two local changes (`bounds.rs`), a long doc line wrapped.
    (11, "b87084d6d47ad080d3f024e711b8b965b0c8151df4d4348f14e9e3cc1a1aa05a"),
    // 12: `jsx_in_js` gives JSX to `.js` only (not `.mjs`, `.cjs`), as the bundlers read them.
    (12, "709a9d0bb2272cf9167bb4908be1bcb4744d0551471601062921ceec44996774"),
    // 13: the spawn calls go through the spawn helpers.
    (13, "8d56589c1ffca6373567141497d33611324606462d9b952da31c50201d62e61a"),
    // 14: `Cargo.toml` declares the test binaries (one integration binary and the stack test); `src/` is the same.
    (14, "910e0c3dacb0121aaab0228c7b46724968fdd3aeaf78fda84526ae77195cfd71"),
    // 15: `Cargo.toml`: the test directories come from `ferrobase-testlog` (mode 0700); `src/` is the same.
    (15, "cc416bccfbaf2608a01c0def8e785e002064293e06d18d1bc3fad67d77ff5b98"),
    // 16: a doc comment (rustdoc warnings); the code is the same.
    (16, "8722ae924f17d44059be94cd942bc0ecf52ba8b16accef4ec9bc5b5bdf6551f0"),
];

fn crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The files that the version covers: `Cargo.toml` (the Oxc versions of the parser and the printer) and each
/// file below `src/`, as paths from the crate with `/`, sorted.
fn covered(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = entry.unwrap_or_else(|e| panic!("{}: {e}", dir.display())).path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                let parts: Vec<String> = relative.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
                found.push(parts.join("/"));
            }
        }
    }
    let mut found = vec!["Cargo.toml".to_string()];
    walk(root, &root.join("src"), &mut found);
    found.sort();
    found
}

/// SHA-256 over, for each covered file, its path and a line end, then the SHA-256 of its bytes in hex and a line
/// end (the form of the vendored hash).
fn hash(root: &Path) -> String {
    let mut list = Sha256::new();
    for path in covered(root) {
        let bytes = std::fs::read(root.join(&path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        list.update(format!("{path}\n{}\n", hex(&Sha256::digest(&bytes))));
    }
    hex(&list.finalize())
}

#[test]
fn the_wrapper_version_follows_the_source_of_the_crate() {
    let versions: Vec<u32> = RECORDED.iter().map(|(version, _)| *version).collect();
    assert!(versions.windows(2).all(|pair| pair[0] < pair[1]), "the versions of RECORDED must rise: {versions:?}");
    let hashes: std::collections::BTreeSet<&str> = RECORDED.iter().map(|(_, hash)| *hash).collect();
    assert_eq!(hashes.len(), RECORDED.len(), "two versions of RECORDED have one hash");
    let Some(&(version, recorded)) = RECORDED.last() else { panic!("RECORDED is empty") };
    let found = hash(&crate_dir());
    assert_eq!(
        (ferrobase_react_compiler::WRAPPER_VERSION, found.as_str()),
        (version, recorded),
        "the source of crates/ferrobase-react-compiler changed (or WRAPPER_VERSION did): change WRAPPER_VERSION in \
         src/lib.rs to {} and re-record: add the line ({}, \"<hash>\") to RECORDED in tests/wrapper_version.rs, with \
         the hash that this message gives on the left after the change",
        version + 1,
        version + 1
    );
}

/// The hash is over exact bytes, so a checkout must not change line ends of the covered files: `.gitattributes`
/// gives them `-text`.
#[test]
fn a_checkout_keeps_the_bytes_of_the_covered_files() {
    let attributes = std::fs::read_to_string(crate_dir().join("../../.gitattributes")).unwrap_or_else(|e| panic!("{e}"));
    for line in ["crates/ferrobase-react-compiler/src/** -text", "crates/ferrobase-react-compiler/Cargo.toml -text"] {
        assert!(attributes.lines().any(|l| l == line), ".gitattributes has no line `{line}`");
    }
}

#[test]
fn a_changed_added_or_deleted_file_changes_the_hash() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(root)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
    };
    write("Cargo.toml", "a\n");
    write("src/lib.rs", "b\n");
    let first = hash(root);
    let expected =
        hex(&Sha256::digest(format!("Cargo.toml\n{}\nsrc/lib.rs\n{}\n", hex(&Sha256::digest(b"a\n")), hex(&Sha256::digest(b"b\n")))));
    assert_eq!(first, expected);
    write("src/lib.rs", "c\n");
    assert_ne!(hash(root), first);
    write("src/lib.rs", "b\n");
    write("Cargo.toml", "z\n");
    assert_ne!(hash(root), first);
    write("Cargo.toml", "a\n");
    write("src/inner/new.rs", "");
    assert_ne!(hash(root), first);
    std::fs::remove_file(root.join("src/inner/new.rs")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hash(root), first);
    std::fs::remove_file(root.join("src/lib.rs")).unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(hash(root), first);
}
