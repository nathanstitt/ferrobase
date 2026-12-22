//! The private files of the client: the contexts file and the file store of credentials (ruling 14). A directory is
//! mode 0700 and a file mode 0600, both owned by the user of the process. A file or a directory with a group or other
//! bit, owned by another user, or that is a symbolic link is refused with `token_store` (exit 1) and not read: the
//! client fails closed, and the user fixes the modes.
//!
//! A write goes to a temp file in the same directory, which is then renamed over the target. A crash leaves the old
//! file or the new file, never a part of one; a temp file that a crash leaves has another name, so no read sees it.

use std::path::Path;

use zeroize::Zeroizing;

use crate::{error::RemoteError, exit::Exit};

/// The largest private file that the client reads. A credential or a contexts file is much smaller.
pub const MAX_PRIVATE_BYTES: u64 = 1024 * 1024;

/// The `token_store` error (exit 1) with `message`.
fn refused(message: impl Into<String>) -> RemoteError {
    RemoteError::new("token_store", message, Exit::Failure)
}

#[cfg(unix)]
mod imp {
    use std::{
        fs::{DirBuilder, File, Metadata, OpenOptions},
        io::{ErrorKind, Read as _, Write as _},
        os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
        path::Path,
    };

    use zeroize::Zeroizing;

    use super::{MAX_PRIVATE_BYTES, refused};
    use crate::{error::RemoteError, ids};

    /// The bits of a mode that give access to the group or to the others.
    const LOOSE_BITS: u32 = 0o077;

    /// Refuses `metadata` of `path` when another user owns it or a group or other bit is set.
    fn check_owner_and_mode(path: &Path, metadata: &Metadata) -> Result<(), RemoteError> {
        if metadata.uid() != nix::unistd::geteuid().as_raw() {
            return Err(refused(format!("{} is owned by another user; the client does not use it", path.display())));
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode & LOOSE_BITS != 0 {
            return Err(refused(format!(
                "{} has mode {mode:o}; the client uses it only with no group or other bit (chmod go-rwx)",
                path.display()
            )));
        }
        Ok(())
    }

    /// Checks the directory `dir` with no link followed. `Ok(false)` when it does not exist.
    fn check_dir(dir: &Path) -> Result<bool, RemoteError> {
        let metadata = match std::fs::symlink_metadata(dir) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(refused(format!("cannot read {}: {error}", dir.display()))),
        };
        if metadata.file_type().is_symlink() {
            return Err(refused(format!("{} is a symbolic link; the client does not follow it", dir.display())));
        }
        if !metadata.is_dir() {
            return Err(refused(format!("{} is not a directory", dir.display())));
        }
        check_owner_and_mode(dir, &metadata)?;
        Ok(true)
    }

    pub(super) fn ensure_private_dir(dir: &Path) -> Result<(), RemoteError> {
        if check_dir(dir)? {
            return Ok(());
        }
        // The directories that this makes are 0700 too, also the missing ones above it.
        match DirBuilder::new().recursive(true).mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) => return Err(refused(format!("cannot make {}: {error}", dir.display()))),
        }
        if check_dir(dir)? { Ok(()) } else { Err(refused(format!("{} is not there after it was made", dir.display()))) }
    }

    /// The parent directory of `path`, which must be private.
    fn parent(path: &Path) -> Result<&Path, RemoteError> {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| refused(format!("{} has no parent directory", path.display())))
    }

    pub(super) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), RemoteError> {
        let dir = parent(path)?;
        ensure_private_dir(dir)?;
        let name = path.file_name().ok_or_else(|| refused(format!("{} has no file name", path.display())))?;
        let temp = dir.join(format!(".{}.tmp-{}", name.to_string_lossy(), ids::new_ulid()?));
        let written = write_new(&temp, bytes)
            .and_then(|()| std::fs::rename(&temp, path).map_err(|error| refused(format!("cannot write {}: {error}", path.display()))));
        if written.is_err() {
            // The temp file of a failed write goes; when it cannot go, it has a name that no read uses.
            let _ = std::fs::remove_file(&temp);
        }
        written?;
        remove_crashed_temps(dir, &name.to_string_lossy())?;
        // The rename and the removes are durable only when the directory is on the disk.
        File::open(dir).and_then(|dir| dir.sync_all()).map_err(|error| refused(format!("cannot write {}: {error}", dir.display())))
    }

    /// Removes the temp files `.<name>.tmp-*` in `dir` that a crashed write of `name` left: each one can hold a full
    /// credential. A write of the same name that runs at this time in another process then fails at its rename, with
    /// an error.
    fn remove_crashed_temps(dir: &Path, name: &str) -> Result<(), RemoteError> {
        let prefix = format!(".{name}.tmp-");
        let failed = |error: std::io::Error| refused(format!("cannot clean {}: {error}", dir.display()));
        for entry in std::fs::read_dir(dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                match std::fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(failed(error)),
                }
            }
        }
        Ok(())
    }

    /// Writes `bytes` to the new file `temp` (mode 0600, no link followed) and puts them on the disk.
    fn write_new(temp: &Path, bytes: &[u8]) -> Result<(), RemoteError> {
        let failed = |error: std::io::Error| refused(format!("cannot write {}: {error}", temp.display()));
        let mut file =
            OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(temp).map_err(failed)?;
        // The mode of `open` is cut by the umask; the file gets exactly 0600.
        file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(failed)?;
        file.write_all(bytes).map_err(failed)?;
        file.sync_all().map_err(failed)
    }

    pub(super) fn read_private(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, RemoteError> {
        if !check_dir(parent(path)?)? {
            return Ok(None);
        }
        // O_NONBLOCK: the open of a FIFO does not wait for a writer; the check below then refuses it.
        let opened = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path);
        let file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                return Err(refused(format!("{} is a symbolic link; the client does not follow it", path.display())));
            }
            Err(error) => return Err(refused(format!("cannot read {}: {error}", path.display()))),
        };
        let metadata = file.metadata().map_err(|error| refused(format!("cannot read {}: {error}", path.display())))?;
        if !metadata.is_file() {
            return Err(refused(format!("{} is not a regular file", path.display())));
        }
        check_owner_and_mode(path, &metadata)?;
        let mut bytes = Zeroizing::new(Vec::new());
        file.take(MAX_PRIVATE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| refused(format!("cannot read {}: {error}", path.display())))?;
        if bytes.len() as u64 > MAX_PRIVATE_BYTES {
            return Err(refused(format!("{} is larger than {MAX_PRIVATE_BYTES} bytes", path.display())));
        }
        Ok(Some(bytes))
    }

    pub(super) fn remove_private(path: &Path) -> Result<bool, RemoteError> {
        if !check_dir(parent(path)?)? {
            return Ok(false);
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(refused(format!("cannot remove {}: {error}", path.display()))),
        }
    }
}

#[cfg(not(unix))]
mod imp {
    //! Mode 0600 has no meaning on this system, so the file store is refused (spec 2b).

    use std::path::Path;

    use zeroize::Zeroizing;

    use super::refused;
    use crate::error::RemoteError;

    fn unavailable() -> RemoteError {
        refused("the file store is not available on this system; use --token-store keychain")
    }

    pub(super) fn ensure_private_dir(_: &Path) -> Result<(), RemoteError> {
        Err(unavailable())
    }

    pub(super) fn write_private(_: &Path, _: &[u8]) -> Result<(), RemoteError> {
        Err(unavailable())
    }

    pub(super) fn read_private(_: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, RemoteError> {
        Err(unavailable())
    }

    pub(super) fn remove_private(_: &Path) -> Result<bool, RemoteError> {
        Err(unavailable())
    }
}

/// Makes the directory `dir` with mode 0700 (also each missing directory above it), or checks that it is private: a
/// directory, not a link, owned by this user, with no group or other bit.
///
/// # Errors
///
/// `token_store` when the directory is not private or cannot be made.
pub fn ensure_private_dir(dir: &Path) -> Result<(), RemoteError> {
    imp::ensure_private_dir(dir)
}

/// Writes `bytes` to `path` with mode 0600, through a temp file in the same private directory and a rename. The
/// directory is made private first. The temp file of a failed write is removed, and after the rename so are the temp
/// files of `path` that a crashed write left.
///
/// # Errors
///
/// `token_store` when the directory is not private or the write fails.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), RemoteError> {
    imp::write_private(path, bytes)
}

/// Reads the private file `path`: `None` when it or its directory does not exist. The bytes are erased on drop.
///
/// # Errors
///
/// `token_store`, with nothing read, when the file or its directory has a group or other bit, is owned by another
/// user, or is a symbolic link; also when the file is not a regular file or is larger than [`MAX_PRIVATE_BYTES`].
pub fn read_private(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, RemoteError> {
    imp::read_private(path)
}

/// Removes the private file `path`: `true` when it was removed, `false` when it was not there.
///
/// # Errors
///
/// `token_store` when the directory is not private or the remove fails.
pub fn remove_private(path: &Path) -> Result<bool, RemoteError> {
    imp::remove_private(path)
}
