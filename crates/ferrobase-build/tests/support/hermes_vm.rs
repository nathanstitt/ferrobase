//! The Hermes VM of the host, which `tools/build-hermesc.sh` builds beside the compiler.
use std::path::{Path, PathBuf};

/// `target/hermesc/hermes` of the workspace, when the file is there.
pub fn hermes_vm() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/hermesc/hermes");
    path.is_file().then_some(path)
}
