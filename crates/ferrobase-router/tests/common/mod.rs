//! The helpers that the test files of the router share.
use std::{os::unix::fs::PermissionsExt as _, path::Path};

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
