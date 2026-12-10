//! The update store under `<data>/ota` (spec section 8):
//!
//! ```text
//! <data>/ota/
//!     lock                    an exclusive lock, held only during a change
//!     updates/<update id>/    a copy of a bundle, never changed: native.json, the launch file, the assets,
//!                             and manifest.json (the One.Updates manifest of section 7)
//! ```
//!
//! An import copies a bundle into a new directory `tmp-<16 hex>` beside `updates/`, verifies the copy, writes each file
//! and directory to the disk, renames it to `updates/<update id>`, and writes `updates/` to the disk. So an update
//! directory is complete or absent, also after a power loss. A read never changes or repairs an update; an import of
//! an id whose directory does not verify (a damaged disk, a hand edit) deletes that directory and copies the bundle
//! again, under the lock.
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};

use ferrobase_build::{
    ManifestError, NativeManifest, Platform, UpdateError, read_native_manifest, read_native_manifest_allowing, update_manifest,
    update_manifest_json,
};

/// The most releases that one (channel, platform, fingerprint) keeps.
pub const MAX_RELEASES: usize = 10;
/// The most channels of a store.
pub const MAX_CHANNELS: usize = 16;
/// The most files of one update (without `native.json`).
pub const MAX_FILES: usize = 10_000;
/// The largest file of an update.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// The `formatVersion` of `index.json`.
pub const INDEX_FORMAT_VERSION: u32 = 1;
/// The channel when none is given.
pub const DEFAULT_CHANNEL: &str = "production";

/// The name of the One.Updates manifest in an update directory.
const MANIFEST: &str = "manifest.json";

/// Whether the store takes a plain JavaScript bundle (only the test flag allows it: a phone runs bytecode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlainJs {
    /// A plain JavaScript bundle is `plain_js_refused`.
    Refuse,
    /// A plain JavaScript bundle is imported.
    Allow,
}

/// An update that is in the store after an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The update id (the name of its directory).
    pub update_id: String,
    /// The bundle id of `native.json`.
    pub bundle_id: String,
    /// The platform of the bundle.
    pub platform: Platform,
    /// The fingerprint of the bundle.
    pub fingerprint: String,
    /// The bytecode version of the launch file; none for plain JavaScript.
    pub bytecode_version: Option<u32>,
    /// False when the store already held the update.
    pub copied: bool,
}

/// An error of the store. Each kind has one stable code ([`OtaError::code`]).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OtaError {
    /// The bundle does not verify against its `native.json`, or a path breaks the grammar of the update id.
    #[error("the bundle in {dir} is not valid: {reason}")]
    BundleInvalid {
        /// The bundle directory.
        dir: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The bundle was built without `--fingerprint`.
    #[error("the bundle in {dir} has no fingerprint: build it with --fingerprint")]
    NoFingerprint {
        /// The bundle directory.
        dir: PathBuf,
    },
    /// A plain JavaScript bundle, without the test flag.
    #[error("the bundle in {dir} is plain JavaScript; only Hermes bytecode is served")]
    PlainJsRefused {
        /// The bundle directory.
        dir: PathBuf,
    },
    /// The store has no such update.
    #[error("the store has no update {id}")]
    UnknownUpdate {
        /// The update id that was asked for.
        id: String,
    },
    /// A release rollback found no release before the current one.
    #[error("{what}")]
    NoEarlierRelease {
        /// What is missing.
        what: String,
    },
    /// More than one active fingerprint, and none was given.
    #[error("{what}")]
    AmbiguousFingerprint {
        /// The fingerprints.
        what: String,
    },
    /// A limit of section 15.
    #[error("{what}")]
    Limit {
        /// The limit and the value.
        what: String,
    },
    /// The store, or an update of it, does not verify.
    #[error("the update store in {dir} is not valid: {reason}")]
    StoreInvalid {
        /// The directory that does not verify.
        dir: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// A file operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// What the store did.
        action: &'static str,
        /// The path.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

impl OtaError {
    /// The stable code of the error (spec section 16).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            OtaError::BundleInvalid { .. } => "ota_bundle_invalid",
            OtaError::NoFingerprint { .. } => "ota_no_fingerprint",
            OtaError::PlainJsRefused { .. } => "plain_js_refused",
            OtaError::UnknownUpdate { .. } => "ota_unknown_update",
            OtaError::NoEarlierRelease { .. } => "no_earlier_release",
            OtaError::AmbiguousFingerprint { .. } => "ota_ambiguous_fingerprint",
            OtaError::Limit { .. } => "ota_limit",
            OtaError::StoreInvalid { .. } => "ota_store_invalid",
            OtaError::Io { .. } => "io_error",
        }
    }
}

/// A closure for `map_err` that makes an [`OtaError::Io`].
fn io(action: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> OtaError {
    let path = path.to_path_buf();
    move |source| OtaError::Io { action, path, source }
}

/// Whether `id` has the form of an update id: 32 lower-case hex characters. Only such a text is joined to a path.
fn is_update_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 16 hex characters from the random keys of the standard hasher (seeded by the operating system for each process).
fn random_hex() -> String {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    format!("{:016x}", hasher.finish())
}

/// Deletes a directory of the store when a change stops before it is kept.
struct TmpDir(Option<PathBuf>);

impl TmpDir {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            // A directory that cannot be deleted stays; the next change sweeps it (Task 12).
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The update store of a data directory.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The store of the data directory `data`: `<data>/ota`. No file is read or written.
    #[must_use]
    pub fn open(data: &Path) -> Store {
        Store { root: data.join("ota") }
    }

    /// The directory of the store, `<data>/ota`.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of an update: `<root>/updates/<update id>`.
    #[must_use]
    pub fn update_dir(&self, update_id: &str) -> PathBuf {
        self.root.join("updates").join(update_id)
    }

    /// Takes the exclusive lock of the store; it is released when the file is dropped.
    fn lock(&self) -> Result<std::fs::File, OtaError> {
        std::fs::create_dir_all(&self.root).map_err(io("create", &self.root))?;
        let path = self.root.join("lock");
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(io("open", &path))?;
        file.lock().map_err(io("lock", &path))?;
        Ok(file)
    }

    /// Copies the bundle in `bundle` into the store (section 8, "Import"). Takes the lock of the store.
    ///
    /// # Errors
    ///
    /// [`OtaError::BundleInvalid`] when the bundle does not verify against its `native.json` or a path breaks the
    /// grammar of the update id; [`OtaError::NoFingerprint`]; [`OtaError::PlainJsRefused`] for a plain JavaScript
    /// bundle with [`PlainJs::Refuse`]; [`OtaError::Limit`] for more than [`MAX_FILES`] files or a file larger than
    /// [`MAX_FILE_BYTES`]; [`OtaError::BundleInvalid`] also when the copy does not verify (the bundle changed while it
    /// was copied); [`OtaError::StoreInvalid`] when `updates/` is a symlink; [`OtaError::Io`]. An update of the same id
    /// that is in the store and does not verify is deleted and copied again.
    pub fn import(&self, bundle: &Path, plain_js: PlainJs) -> Result<Imported, OtaError> {
        let invalid = |reason: String| OtaError::BundleInvalid { dir: bundle.to_path_buf(), reason };
        let native = read_native_manifest(bundle).map_err(|error: ManifestError| invalid(error.to_string()))?;
        let Some(fingerprint) = native.fingerprint.clone() else { return Err(OtaError::NoFingerprint { dir: bundle.to_path_buf() }) };
        if native.launch == "bundle.js" && plain_js == PlainJs::Refuse {
            return Err(OtaError::PlainJsRefused { dir: bundle.to_path_buf() });
        }
        if native.files.len() > MAX_FILES {
            return Err(OtaError::Limit {
                what: format!("the bundle in {} has {} files; an update has at most {MAX_FILES}", bundle.display(), native.files.len()),
            });
        }
        if let Some((path, entry)) = native.files.iter().find(|(_, entry)| entry.bytes > MAX_FILE_BYTES) {
            return Err(OtaError::Limit {
                what: format!(
                    "{path} of the bundle in {} has {} bytes; a file has at most {MAX_FILE_BYTES}",
                    bundle.display(),
                    entry.bytes
                ),
            });
        }
        let platform = native.platform.parse::<Platform>().map_err(invalid)?;
        let manifest = update_manifest(&native).map_err(|error| match error {
            UpdateError::NoFingerprint => OtaError::NoFingerprint { dir: bundle.to_path_buf() },
            other => invalid(other.to_string()),
        })?;
        let id = manifest.id.clone();
        let json = update_manifest_json(&manifest);
        let imported = |copied| Imported {
            update_id: id.clone(),
            bundle_id: native.bundle_id.clone(),
            platform,
            fingerprint: fingerprint.clone(),
            bytecode_version: native.bytecode_version,
            copied,
        };

        let _lock = self.lock()?;
        let updates = self.updates_dir(true)?;
        let target = updates.join(&id);
        match std::fs::symlink_metadata(&target) {
            Ok(_) => match self.verify_update(&id) {
                Ok(_) => return Ok(imported(false)),
                // A damaged copy of this id (a power loss, a hand edit): the bundle proves the content of the id, so
                // the import deletes the copy and makes it again. A read never repairs.
                Err(OtaError::StoreInvalid { .. }) => remove_entry(&target)?,
                Err(other) => return Err(other),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("read", &target)(error)),
        }
        let tmp_path = self.root.join(format!("tmp-{}", random_hex()));
        std::fs::create_dir(&tmp_path).map_err(io("create", &tmp_path))?;
        let tmp = TmpDir(Some(tmp_path.clone()));
        let mut dirs = std::collections::BTreeSet::from([tmp_path.clone()]);
        for path in native.files.keys().map(String::as_str).chain(["native.json"]) {
            let to = tmp_path.join(path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(io("create", parent))?;
                dirs.extend(parent.ancestors().take_while(|dir| dir.starts_with(&tmp_path)).map(Path::to_path_buf));
            }
            std::fs::copy(bundle.join(path), &to).map_err(io("copy", &bundle.join(path)))?;
            sync(&to)?;
        }
        let manifest_path = tmp_path.join(MANIFEST);
        std::fs::write(&manifest_path, &json).map_err(io("write", &manifest_path))?;
        sync(&manifest_path)?;
        // The source can change during the copy: the copy must be the bundle that was read. A copy that does not
        // verify is the bundle's fault, not the store's.
        let copy_invalid =
            |reason: String| OtaError::BundleInvalid { dir: bundle.to_path_buf(), reason: format!("its copy does not verify: {reason}") };
        let (copied, copied_json) = verify_dir(&tmp_path, &id).map_err(|error| match error {
            OtaError::StoreInvalid { reason, .. } => copy_invalid(reason),
            other => other,
        })?;
        if copied != native || copied_json != json {
            return Err(copy_invalid("the bundle changed while it was copied".into()));
        }
        // Each file and directory is on the disk before the rename, and the rename is on the disk after it: a power
        // loss leaves the update complete or absent.
        for dir in dirs.iter().rev() {
            sync(dir)?;
        }
        std::fs::rename(&tmp_path, &target).map_err(io("rename", &tmp_path))?;
        tmp.keep();
        sync(&updates)?;
        Ok(imported(true))
    }

    /// `<root>/updates`, which must be a directory of the store and not a symlink to another place. With `create`, an
    /// absent directory is made.
    fn updates_dir(&self, create: bool) -> Result<PathBuf, OtaError> {
        let updates = self.root.join("updates");
        match std::fs::symlink_metadata(&updates) {
            Ok(meta) if meta.file_type().is_symlink() => Err(OtaError::StoreInvalid {
                dir: updates,
                reason: "is a symlink; the store keeps its updates in a directory of its own".into(),
            }),
            Ok(meta) if !meta.is_dir() => Err(OtaError::StoreInvalid { dir: updates, reason: "is not a directory".into() }),
            Ok(_) => Ok(updates),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    std::fs::create_dir_all(&updates).map_err(io("create", &updates))?;
                }
                Ok(updates)
            }
            Err(error) => Err(io("read", &updates)(error)),
        }
    }

    /// Verifies an update of the store and gives its native manifest and the bytes of its `manifest.json`.
    ///
    /// # Errors
    ///
    /// [`OtaError::UnknownUpdate`] when `update_id` is no update id or the store has no such directory;
    /// [`OtaError::StoreInvalid`] when the directory does not verify or `updates/` is a symlink; [`OtaError::Io`] when
    /// the directory cannot be read. A read changes nothing: it never repairs.
    pub fn verify_update(&self, update_id: &str) -> Result<(NativeManifest, String), OtaError> {
        let unknown = || OtaError::UnknownUpdate { id: update_id.to_string() };
        if !is_update_id(update_id) {
            return Err(unknown());
        }
        let dir = self.updates_dir(false)?.join(update_id);
        match std::fs::symlink_metadata(&dir) {
            Ok(_) => verify_dir(&dir, update_id),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(unknown()),
            Err(error) => Err(io("read", &dir)(error)),
        }
    }
}

/// Writes the file or directory `path` to the disk (`fsync`).
fn sync(path: &Path) -> Result<(), OtaError> {
    std::fs::File::open(path).and_then(|file| file.sync_all()).map_err(io("sync", path))
}

/// Deletes an entry of `updates/` that does not verify: a directory with what is in it, or a file or symlink (not its
/// target).
fn remove_entry(path: &Path) -> Result<(), OtaError> {
    let meta = std::fs::symlink_metadata(path).map_err(io("read", path))?;
    if meta.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }.map_err(io("delete", path))
}

/// The checks of an update directory: it verifies against its `native.json` with `manifest.json` beside it, the bytes
/// of `manifest.json` are the manifest of that `native.json`, and its update id is `id`.
fn verify_dir(dir: &Path, id: &str) -> Result<(NativeManifest, String), OtaError> {
    let invalid = |reason: String| OtaError::StoreInvalid { dir: dir.to_path_buf(), reason };
    let meta = std::fs::symlink_metadata(dir).map_err(|error| invalid(error.to_string()))?;
    if !meta.is_dir() {
        return Err(invalid("is not a directory".into()));
    }
    let native = read_native_manifest_allowing(dir, &[MANIFEST]).map_err(|error| invalid(error.to_string()))?;
    let manifest = update_manifest(&native).map_err(|error| invalid(error.to_string()))?;
    let expected = update_manifest_json(&manifest);
    let path = dir.join(MANIFEST);
    let found = std::fs::read(&path).map_err(|error| invalid(format!("cannot read {MANIFEST}: {error}")))?;
    if found != expected.as_bytes() {
        return Err(invalid(format!("{MANIFEST} is not the manifest of its native.json")));
    }
    if manifest.id != id {
        return Err(invalid(format!("the update id of its files is {}, not {id}", manifest.id)));
    }
    Ok((native, expected))
}
