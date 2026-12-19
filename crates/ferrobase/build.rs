//! Embeds the Hermes compiler in the `ferrobase` binary when one is present: the file that
//! `FERROBASE_HERMESC` names (a relative path is relative to the workspace root), else
//! `<workspace>/target/hermesc/hermesc` (built by `tools/build-hermesc.sh`). The file is copied to
//! `OUT_DIR/hermesc`, and `cfg(hermesc_embedded)` is set; `src/hermesc.rs` includes it. With no compiler
//! the binary builds too, and `build-native` then needs `--plain-js`. A `FERROBASE_HERMESC` that names
//! no file stops the build with a message, and so does a missing compiler when `FERROBASE_REQUIRE_HERMESC`
//! is `1` (CI sets it; see `build_guard.rs`).
//!
//! Cargo runs this script again when `target/hermesc/hermesc.stamp` changes. `tools/build-hermesc.sh`
//! writes new content to the stamp only when it installs a new compiler, so a run of the script with
//! nothing to do causes no rebuild, and the script changes no file of the repository.
mod build_guard;

use std::{
    fs::File,
    path::{Path, PathBuf},
    time::SystemTime,
};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(hermesc_embedded)");
    println!("cargo::rerun-if-env-changed=FERROBASE_HERMESC");
    println!("cargo::rerun-if-env-changed=FERROBASE_REQUIRE_HERMESC");
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let workspace = manifest_dir.join("../..");
    let workspace = workspace.canonicalize().unwrap_or(workspace);
    let source = match std::env::var_os("FERROBASE_HERMESC") {
        Some(named) => {
            let named = workspace.join(named);
            if !named.is_file() {
                fail(&format!(
                    "FERROBASE_HERMESC names {}, which is not a file (a relative path is relative to the workspace root, {}). Build the compiler with tools/build-hermesc.sh, or unset FERROBASE_HERMESC",
                    named.display(),
                    workspace.display()
                ));
            }
            named
        }
        None => workspace.join("target/hermesc/hermesc"),
    };
    watch_stamp(&workspace.join("target/hermesc"));
    // Cargo runs this script again when the file changes or goes away. A watch on a missing file makes
    // Cargo run the script, and build the binary again, on every build; so a missing compiler has no
    // watch, and the stamp tells Cargo that `tools/build-hermesc.sh` installed one. Cargo compares
    // modification times only: a compiler put there by hand is seen when a compiler was there at the
    // last run of this script and the new file is newer; else only after the compiler script runs.
    if let Some(message) = build_guard::refusal(std::env::var_os("FERROBASE_REQUIRE_HERMESC").as_deref(), source.is_file()) {
        fail(&message);
    }
    if source.is_file() {
        println!("cargo::rerun-if-changed={}", source.display());
        embed(&source);
    }
}

/// Watches `<dir>/hermesc.stamp`. A missing stamp is created first, with the oldest modification time:
/// a stamp that this run creates must not make Cargo run the script again at the next build.
fn watch_stamp(dir: &Path) {
    let stamp = dir.join("hermesc.stamp");
    if !stamp.is_file() {
        let created =
            std::fs::create_dir_all(dir).and_then(|()| File::create(&stamp)).and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH));
        if let Err(error) = created {
            fail(&format!("cannot create the Hermes compiler stamp {}: {error}", stamp.display()));
        }
    }
    println!("cargo::rerun-if-changed={}", stamp.display());
}

/// Stops the build with `message` on stderr, which Cargo shows, and no panic text around it.
fn fail(message: &str) -> ! {
    eprintln!("error: {message}");
    std::process::exit(1);
}

fn embed(source: &Path) {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let target = out_dir.join("hermesc");
    if let Err(error) = std::fs::copy(source, &target) {
        fail(&format!("cannot copy the Hermes compiler {} to {}: {error}", source.display(), target.display()));
    }
    println!("cargo::rustc-cfg=hermesc_embedded");
}
