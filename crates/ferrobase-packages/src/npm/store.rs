//! The store of unpacked npm tarballs: `<data>/packages/store/sha512/<aa>/<bb>/<hex>/` (ruling 11).
//!
//! An entry is unpacked into `tmp/<ulid>/`, renamed into place and then made read-only (files 0444, directories
//! 0555). An entry that exists is never written again and never changed. A reader trusts an entry by its name.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ferrobase_data::UlidMaker;
use sha2::{Digest, Sha512};

use super::Integrity;
use super::tarball::{TarballError, UnpackLimits, WRITE_FAILED, unpack};

/// The most tries to make a new directory in `tmp/` (each try takes the next ULID).
const MAX_TMP_TRIES: u32 = 16;

/// The store of one data directory (`<data>/packages/store/`). A value, never a global.
#[derive(Debug)]
pub struct Store {
    root: PathBuf,
    ids: Mutex<UlidMaker>,
}

/// A failure of [`Store::put`].
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The tarball is refused.
    #[error(transparent)]
    Tarball(#[from] TarballError),
    /// The tarball does not match its integrity value; no byte was written.
    #[error("npm_integrity_mismatch: the tarball does not match its integrity value")]
    Mismatch,
    /// A write of the store failed.
    #[error("cannot write the store: {0}")]
    Io(String),
}

/// What a trim deleted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TrimReport {
    /// The hex of each deleted entry, sorted.
    pub removed: Vec<String>,
}

fn private_dirs() -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
}

fn io_error(error: &io::Error) -> StoreError {
    StoreError::Io(error.to_string())
}

impl Store {
    /// Opens the store of the data directory `data`: makes `store/sha512` and `store/tmp`, mode 0700.
    ///
    /// # Errors
    /// An I/O error.
    pub fn open(data: &Path) -> io::Result<Store> {
        let root = data.join("packages").join("store");
        private_dirs().create(root.join("sha512"))?;
        private_dirs().create(root.join("tmp"))?;
        Ok(Store { root, ids: Mutex::new(UlidMaker::default()) })
    }

    /// The directory of the entry of `integrity`: of the first of its values that has an entry, else of its first value.
    /// (`put` files an entry by the value that the bytes matched.)
    #[must_use]
    pub fn entry_dir(&self, integrity: &Integrity) -> PathBuf {
        let dirs: Vec<PathBuf> = integrity.hexes().iter().map(|hex| self.dir_of(hex)).collect();
        let found = dirs.iter().find(|dir| is_dir(dir)).or_else(|| dirs.first());
        found.cloned().unwrap_or_else(|| self.dir_of(""))
    }

    /// True when the entry of one value of `integrity` exists.
    #[must_use]
    pub fn contains(&self, integrity: &Integrity) -> bool {
        integrity.hexes().iter().any(|hex| is_dir(&self.dir_of(hex)))
    }

    /// `sha512/<aa>/<bb>/<hex>`.
    fn dir_of(&self, hex: &str) -> PathBuf {
        self.root.join("sha512").join(hex.get(0..2).unwrap_or_default()).join(hex.get(2..4).unwrap_or_default()).join(hex)
    }

    /// Checks `tgz` against `integrity`, unpacks it into `tmp/<ulid>/`, renames it into place, makes it read-only.
    /// An entry that exists is kept and `tgz` is not unpacked.
    ///
    /// # Errors
    /// [`StoreError`].
    pub fn put(&self, integrity: &Integrity, tgz: &[u8], limits: &UnpackLimits) -> Result<PathBuf, StoreError> {
        if !integrity.matches(tgz) {
            return Err(StoreError::Mismatch);
        }
        // The entry is filed by the value that the bytes matched (one of the values of `integrity`).
        let integrity = &Integrity::of_bytes(tgz);
        let entry = self.entry_dir(integrity);
        if self.contains(integrity) {
            // A stop between the rename and the last mode change of an earlier put left the top writable.
            seal_top(&entry).map_err(|error| io_error(&error))?;
            return Ok(entry);
        }
        let tmp = self.new_tmp(integrity).map_err(|error| io_error(&error))?;
        if let Err(error) = unpack(tgz, &tmp, limits) {
            remove_tmp(&tmp);
            if error.code == WRITE_FAILED {
                return Err(StoreError::Io(error.to_string()));
            }
            return Err(StoreError::Tarball(error));
        }
        // The directories below the top are read-only before the rename; the top is made read-only after it, as a
        // rename of a directory needs write permission on that directory (fact B3).
        let placed = seal_below(&tmp).and_then(|()| match entry.parent() {
            Some(parent) => private_dirs().create(parent),
            None => Ok(()),
        });
        if let Err(error) = placed {
            remove_tmp(&tmp);
            return Err(io_error(&error));
        }
        if let Err(error) = fs::rename(&tmp, &entry) {
            remove_tmp(&tmp);
            // Another put of the same bytes renamed its copy first: that entry is the same.
            if self.contains(integrity) {
                seal_top(&entry).map_err(|error| io_error(&error))?;
                return Ok(entry);
            }
            return Err(io_error(&error));
        }
        if let Err(error) = seal_top(&entry) {
            // A writable entry is never left in place: a later put unpacks it again.
            if let Err(remove_error) = remove_any(&entry) {
                tracing::warn!(path = %entry.display(), error = %remove_error, "cannot delete an npm store entry that is not read-only");
            }
            return Err(io_error(&error));
        }
        Ok(entry)
    }

    /// Deletes each entry whose hex is not in `keep`, and each directory of `tmp/`.
    ///
    /// # Errors
    /// An I/O error.
    pub fn trim(&self, keep: &BTreeSet<String>) -> io::Result<TrimReport> {
        let mut report = TrimReport::default();
        for first in sub_dirs(&self.root.join("sha512"))? {
            for second in sub_dirs(&first)? {
                for item in fs::read_dir(&second)? {
                    let item = item?;
                    let name = item.file_name().to_string_lossy().into_owned();
                    if keep.contains(&name) {
                        continue;
                    }
                    remove_any(&item.path())?;
                    report.removed.push(name);
                }
                remove_if_empty(&second)?;
            }
            remove_if_empty(&first)?;
        }
        for item in fs::read_dir(self.root.join("tmp"))? {
            remove_any(&item?.path())?;
        }
        report.removed.sort();
        Ok(report)
    }

    /// A new directory `tmp/<ulid>/` (mode 0700).
    fn new_tmp(&self, integrity: &Integrity) -> io::Result<PathBuf> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let now_ms = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        let mut last_error = None;
        for _ in 0..MAX_TMP_TRIES {
            // The random part needs no secret: `create` refuses a name that is there, and the next try takes the
            // next ULID.
            let id = self.ids.lock().unwrap_or_else(PoisonError::into_inner).next(now_ms, |random| {
                let mut hasher = Sha512::new();
                hasher.update(integrity.hex().as_bytes());
                hasher.update(now.as_nanos().to_be_bytes());
                hasher.update(std::process::id().to_be_bytes());
                let digest = hasher.finalize();
                for (byte, value) in random.iter_mut().zip(digest.iter()) {
                    *byte = *value;
                }
            });
            let dir = self.root.join("tmp").join(id);
            match builder.create(&dir) {
                Ok(()) => return Ok(dir),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("no free name in store/tmp")))
    }
}

/// True when `path` is a directory (a link is not followed).
fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}

/// The directories directly below `dir` (links not followed).
fn sub_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            dirs.push(item.path());
        }
    }
    Ok(dirs)
}

fn remove_if_empty(dir: &Path) -> io::Result<()> {
    if fs::read_dir(dir)?.next().is_none() {
        fs::remove_dir(dir)?;
    }
    Ok(())
}

/// Deletes `path`: a directory after it is made writable, else the file or the link itself.
fn remove_any(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_dir() {
        make_writable(path)?;
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Deletes a directory of `tmp/` after a failed put; the trim deletes what is left when this fails.
fn remove_tmp(tmp: &Path) {
    if let Err(error) = remove_any(tmp) {
        tracing::warn!(path = %tmp.display(), error = %error, "cannot delete a directory of the npm store tmp");
    }
}

/// Sets the top directory of an entry to 0555 and reads the mode back.
fn seal_top(entry: &Path) -> io::Result<()> {
    if fs::symlink_metadata(entry)?.permissions().mode() & 0o7777 != 0o555 {
        fs::set_permissions(entry, Permissions::from_mode(0o555))?;
    }
    if fs::symlink_metadata(entry)?.permissions().mode() & 0o7777 == 0o555 {
        Ok(())
    } else {
        Err(io::Error::other("the store entry is not read-only after its mode change"))
    }
}

/// Sets each directory below `top` (not `top`) to 0555 and each file to 0444; links are not followed.
fn seal_below(top: &Path) -> io::Result<()> {
    for item in fs::read_dir(top)? {
        let item = item?;
        let file_type = item.file_type()?;
        let path = item.path();
        if file_type.is_dir() {
            seal_below(&path)?;
            fs::set_permissions(&path, Permissions::from_mode(0o555))?;
        } else if file_type.is_file() {
            fs::set_permissions(&path, Permissions::from_mode(0o444))?;
        }
    }
    Ok(())
}

/// Makes each entry below `path` writable (the trim's first step): directories 0755, files 0644; links are not
/// followed.
pub(crate) fn make_writable(path: &Path) -> io::Result<()> {
    let file_type = fs::symlink_metadata(path)?.file_type();
    if file_type.is_dir() {
        fs::set_permissions(path, Permissions::from_mode(0o755))?;
        for item in fs::read_dir(path)? {
            make_writable(&item?.path())?;
        }
    } else if file_type.is_file() {
        fs::set_permissions(path, Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// Makes the store of the data directory `data` writable, so the tempdir of a test can drop.
///
/// # Errors
/// An I/O error.
#[cfg(feature = "test-support")]
pub fn make_writable_for_tests(data: &Path) -> io::Result<()> {
    let root = data.join("packages").join("store");
    if !root.exists() {
        return Ok(());
    }
    make_writable(&root)
}
