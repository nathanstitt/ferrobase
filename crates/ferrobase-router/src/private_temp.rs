//! Temporary directories of the router. `tempfile` makes a directory with the mode of the umask (0755 under 022, in
//! the world-readable `/tmp`), so every temporary directory of production code comes from here, with mode 0700.
//! `tools/check-private-tempdir.sh` fails on any other.

/// A new temporary directory, mode 0700, with a name that starts with `prefix`. Its path has no symbolic link, as the
/// router refuses a path with one and the temporary directory of the system can be below a link (`/var` of macOS).
///
/// # Errors
///
/// The error of the system when the directory cannot be made.
pub fn private_tempdir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let parent = std::env::temp_dir().canonicalize()?;
    tempfile::Builder::new().prefix(prefix).permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(parent)
}
