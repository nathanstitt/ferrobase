//! Temporary directories of the commands. `tempfile` makes a directory with the mode of the umask (0755 under 022, in
//! the world-readable `/tmp`), so every temporary directory of production code comes from here, with mode 0700.
//! Test code uses `ferrobase_testlog::private_tempdir` (also mode 0700). `tools/check-private-tempdir.sh` fails on any
//! other.

/// A new temporary directory, mode 0700, with a name that starts with `prefix`.
///
/// # Errors
///
/// The error of the system when the directory cannot be made.
pub(crate) fn private_tempdir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new().prefix(prefix).permissions(std::fs::Permissions::from_mode(0o700)).tempdir()
}

/// The mode bits (`0o777`) of `path`, for the tests of the temporary directories.
#[cfg(test)]
pub(crate) fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(test)]
mod tests {
    use super::{mode_of, private_tempdir};

    #[test]
    fn a_private_tempdir_has_mode_0700_and_the_prefix() {
        let dir = private_tempdir("ferrobase-x-").unwrap();
        assert_eq!(mode_of(dir.path()), 0o700);
        assert!(dir.path().file_name().unwrap().to_str().unwrap().starts_with("ferrobase-x-"));
    }
}
