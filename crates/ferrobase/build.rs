//! Embeds the Hermes compiler in the `ferrobase` binary when one is present: the file that
//! `FERROBASE_HERMESC` names, else `<workspace>/target/hermesc/hermesc` (built by
//! `tools/build-hermesc.sh`). The file is copied to `OUT_DIR/hermesc`, and `cfg(hermesc_embedded)` is
//! set; `src/hermesc.rs` includes it. With no compiler the binary builds too, and `build-native` then
//! needs `--plain-js`.
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(hermesc_embedded)");
    println!("cargo::rerun-if-env-changed=FERROBASE_HERMESC");
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let default = manifest_dir.join("../../target/hermesc/hermesc");
    let source = match std::env::var_os("FERROBASE_HERMESC") {
        Some(named) => {
            let named = PathBuf::from(named);
            assert!(named.is_file(), "FERROBASE_HERMESC names {}, which is not a file", named.display());
            named
        }
        None => default,
    };
    // Cargo runs this script again when the file changes or goes away. A watch on a missing file makes
    // Cargo run the script, and build the binary again, on every build; so a missing compiler has no
    // watch, and `tools/build-hermesc.sh` touches this file when it is done, which makes Cargo run the
    // script again. Cargo compares modification times only: a compiler that is copied in with an old
    // time (`cp -p`) is not seen until this file is touched or the compiler script runs again.
    if source.is_file() {
        println!("cargo::rerun-if-changed={}", source.display());
        embed(&source);
    }
}

fn embed(source: &Path) {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let target = out_dir.join("hermesc");
    std::fs::copy(source, &target)
        .unwrap_or_else(|e| panic!("cannot copy the Hermes compiler {} to {}: {e}", source.display(), target.display()));
    println!("cargo::rustc-cfg=hermesc_embedded");
}
