//! The helpers that the test files of the router share.
use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

/// The `ferrobase` binary of the workspace build: the file `ferrobase` in the nearest directory above the test binary
/// that holds one (`target/debug/ferrobase` for `target/debug/deps/<test>` and for the build directory layout
/// `target/debug/build/<package>/<hash>/<test>`). A test that needs it fails when it is absent; it never skips.
pub fn ferrobase_bin() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let found = exe.ancestors().skip(1).map(|dir| dir.join("ferrobase")).find(|bin| bin.is_file());
    found.unwrap_or_else(|| panic!("no file `ferrobase` above {}: run `cargo build -p ferrobase --features test-support`", exe.display()))
}

/// A fake `ferrobase` binary in `dir`: a `/bin/sh` script with the body `body`, mode 0700. The helper gives it the
/// arguments of a form; the script does not read them.
pub fn fake_bin(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

/// A new temporary directory of the test, mode 0700, below `parent`.
pub fn private_dir_in(parent: &Path) -> tempfile::TempDir {
    tempfile::Builder::new().prefix("router-").permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(parent).unwrap()
}

/// A new temporary directory of the test, mode 0700.
pub fn private_dir() -> tempfile::TempDir {
    private_dir_in(&std::env::temp_dir())
}

/// The smallest `router.toml`: the keys that have no default.
pub const MINIMAL: &str = r#"
[router]
baseDomain = "example.test"
ferrobaseBin = "/usr/local/bin/ferrobase"

[router.http]
bind = "127.0.0.1:0"
"#;

/// The mode bits (`0o7777`) of `path`, with no follow of a link.
pub fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}
