//! Temporary directories of the tests, mode 0700. `tempfile` makes a directory with the mode of the umask (0755 under
//! 022, in the world-readable `/tmp`), so another user of the machine could read the databases and keys of a test.
//! Every temporary directory of test code comes from here; `tools/check-private-tempdir.sh` fails on any other.
//!
//! Each function panics with a message when the directory cannot be made (test code only).

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tempfile::{Builder, TempDir};

/// A builder that makes the directory with mode 0700 at `mkdir` time (no window at the mode of the umask).
fn private_builder<'a, 'b>() -> Builder<'a, 'b> {
    let mut builder = Builder::new();
    builder.permissions(Permissions::from_mode(0o700));
    builder
}

/// A new temporary directory, mode 0700, in the temporary directory of the system.
#[must_use]
pub fn private_tempdir() -> TempDir {
    private_builder().tempdir().unwrap_or_else(|e| panic!("make a private temporary directory: {e}"))
}

/// A new temporary directory, mode 0700, in `parent`.
#[must_use]
pub fn private_tempdir_in(parent: &Path) -> TempDir {
    private_builder().tempdir_in(parent).unwrap_or_else(|e| panic!("make a private temporary directory in {}: {e}", parent.display()))
}

/// A new temporary directory, mode 0700, in the temporary directory of the system, with a name that starts with
/// `prefix`.
#[must_use]
pub fn private_tempdir_with_prefix(prefix: &str) -> TempDir {
    private_builder()
        .prefix(prefix)
        .tempdir()
        .unwrap_or_else(|e| panic!("make a private temporary directory with the prefix {prefix:?}: {e}"))
}

/// A new temporary directory, mode 0700, in `parent`, with a name that starts with `prefix`.
#[must_use]
pub fn private_tempdir_in_with_prefix(parent: &Path, prefix: &str) -> TempDir {
    private_builder()
        .prefix(prefix)
        .tempdir_in(parent)
        .unwrap_or_else(|e| panic!("make a private temporary directory with the prefix {prefix:?} in {}: {e}", parent.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::{private_tempdir, private_tempdir_in, private_tempdir_in_with_prefix, private_tempdir_with_prefix};

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn each_private_tempdir_has_mode_0700() {
        let plain = private_tempdir();
        assert_eq!(mode_of(plain.path()), 0o700);

        let child = private_tempdir_in(plain.path());
        assert_eq!(mode_of(child.path()), 0o700);
        assert_eq!(child.path().parent(), Some(plain.path()));

        let prefixed = private_tempdir_with_prefix("ferrobase-x-");
        assert_eq!(mode_of(prefixed.path()), 0o700);
        assert!(prefixed.path().file_name().unwrap().to_str().unwrap().starts_with("ferrobase-x-"));

        let both = private_tempdir_in_with_prefix(plain.path(), "fb");
        assert_eq!(mode_of(both.path()), 0o700);
        assert_eq!(both.path().parent(), Some(plain.path()));
        assert!(both.path().file_name().unwrap().to_str().unwrap().starts_with("fb"));
    }
}
