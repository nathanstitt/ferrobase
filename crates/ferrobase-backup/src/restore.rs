//! The restore (ruling 18 of the plan).
//!
//! A restore takes a sealed set from a target into a data directory that no server uses (the caller holds the lock of the
//! data directory). The order is the safety of it:
//!
//! 1. A database in the data directory stops the restore unless `replace` is given, before any read of the target.
//! 2. The seal binds the manifest. Each name of the manifest passes its form check before it becomes a path.
//! 3. Each file of the set (the database, the list of blobs, each part) goes to a private staging directory
//!    `<data>/restore/<set>/`, and its size and SHA-256 must be the numbers of the manifest.
//! 4. The staged database passes `integrity_check`.
//! 5. Each blob of the list that the local files store does not have comes from the pool, and its SHA-256 must be its name,
//!    before it is added to the store.
//! 6. Only then the staged database gets a new database id and a new backup owner id, loses its `_file_store` row, and
//!    is synced.
//! 7. The switch: first each destination is checked (no link in any directory of the way, one device, no stray file), and
//!    nothing is renamed when one fails. Then the marker `<data>/restore/switching` is written (it names the `replaced/`
//!    directory of the run), and the old `db/` (with `--replace`), the old `backups/` (with and without `--replace`: its
//!    sets and owner records belong to the deployment that made them) and the old part files (also of a registered part
//!    that the set does not hold) go to `<data>/replaced/<time>/` (never deleted), then the new parts and last the new
//!    database are renamed into place, and the marker is removed. An error rolls the renames back, and the marker stays
//!    when a rename cannot be confirmed or put back. A crash leaves the marker; `Database::open` refuses the data directory
//!    while it exists (so serve, dev, the auth commands and `files migrate-store` all stop), and a rerun of the same
//!    restore (same set, same `--replace` flag, which the marker records) finishes the switch into the same `replaced/`
//!    directory. Another set or flag is refused before any read of the target. The restore itself never opens the database
//!    through `Database::open`, so it needs no way past that gate.
//!
//! A blob that the local files store has already is not read again: a corrupt blob that is in the store stays. (Note for
//! the README, task 12.)
//!
//! The restore only reads the target. It removes files only inside `<data>/restore/` (its staging directory, and that
//! directory when it is empty) and `<data>/files/tmp/` (its own temp files). A link in the data directory or in the staging
//! directory is never followed.

use crate::BackupError;
use crate::copy::{check_integrity, read_database_id, sqlite_error};
use crate::key::BackupKey;
use crate::manifest::{Kind, MANIFEST_MAX_BYTES, Manifest, PartEntry, SetId, is_lower_hex, stamp_of};
use crate::parts::BackupParts;
use crate::prune::read_sealed_manifest;
use crate::target::{Target, hash_file, open_plain};
use crate::writer::hash12;
use ferrobase_data::files::LocalBlobs;
use ferrobase_data::restore_marker::{CutRestore, cut_restore};
use ferrobase_data::{BackupOwnerError, DatabaseIdError, replace_backup_owner_id, replace_database_id};
use rusqlite::OpenFlags;
use std::fs::{DirBuilder, File};
use std::io::{BufRead, BufReader, ErrorKind, Read as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

/// The largest blob that the restore reads: the largest upload of part 1e-2 (100 GiB).
pub const MAX_BLOB_BYTES: u64 = 100 * 1024 * 1024 * 1024;
/// The hashes of one page of the list of blobs.
const LIST_PAGE: usize = 1_000;

/// What a restore with another master key loses (ruling 19). The restore prints it; it holds no secret.
pub const KEY_LOSS_WARNING: &str = "A set holds no master key. The start of this data directory needs the master key of the deployment that made \
the set (FERROBASE_SECRET_KEY, or the file secret.key). With another master key, `ferrobase auth reset-secrets --yes` \
starts again with a new key. It loses each TOTP enrolment and recovery code, each provider secret, each app password, each stored \
configuration secret (the table _secrets), the TLS certificates and the ACME account (the next start orders the \
certificates again), and it ends each session.";

/// What a restore says about the backup target (ruling 18, and ruling 1 of the final review): the old target belongs to
/// the backup owner id of the deployment that made the set.
pub const OLD_TARGET_NOTICE: &str = "The restored database has a new database id and a new backup owner id. The backup directory or prefix that holds \
the old sets belongs to the deployment that made them, so the restored deployment cannot use it. Give the restored deployment a new backup.dir \
or backup.s3.prefix.";

/// The inputs of a restore (ruling 18).
pub struct RestoreArgs<'a> {
    /// The target that holds the set. The restore only reads it.
    pub target: &'a dyn Target,
    /// The set to restore.
    pub set: SetId,
    /// The data directory, which the caller holds with its lock.
    pub data: &'a Path,
    /// Whether an existing database may be moved aside.
    pub replace: bool,
    /// Whether the target is the pre-migration directory (`--from pre-migration`). The marker records it, so that the
    /// rerun text has the flag.
    pub pre_migration: bool,
    /// The backup key, for an encrypted target.
    pub key: Option<&'a BackupKey>,
    /// The registered parts: they say where the files of the parts go.
    pub parts: &'a BackupParts,
    /// The time of the restore in ms since the epoch (the name of the `replaced` directory).
    pub at_ms: i64,
}

/// What a restore did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// The set.
    pub set: SetId,
    /// Its kind.
    pub kind: Kind,
    /// The database id of the set (16 lower-case hex characters).
    pub old_database_id: String,
    /// The database id that the restored database has now.
    pub new_database_id: String,
    /// The blobs that the set names.
    pub blobs: u64,
    /// The blobs that the restore added to the files store.
    pub blobs_restored: u64,
    /// The blobs that the files store had.
    pub blobs_present: u64,
    /// The blobs that the set could not hold because they were lost before it was made (`missing.txt`): the restored rows
    /// that name them have no file.
    pub blobs_missing: u64,
    /// The directory where the old files went (the old `db/` with `--replace`, the old `backups/`, old parts), if any. A
    /// rerun of a cut restore names the directory of the first run.
    pub replaced: Option<PathBuf>,
    /// Whether `<data>/backups` (sets and owner records of the deployment that made them) went to `replaced/`.
    pub backups_moved: bool,
}

/// A part of the set that a registered part takes.
struct PartPlan {
    /// The staged file.
    staged: PathBuf,
    /// Where the file goes, relative to the data directory (checked at the registration of the part).
    place: PathBuf,
    entry: PartEntry,
}

/// Restores a sealed set into the data directory (ruling 18).
///
/// # Errors
/// `BackupError::{NotSealed, Tampered, WrongKey, NoKey, BadManifest, BlobMissing, BlobCorrupt, Integrity, Exists,
/// PartMissing, UnsafeData, Io, S3, …}`. Each error before the switch leaves the data directory as it was, except blobs
/// added to `<data>/files` (each checked) and the staging directory.
pub async fn restore(args: RestoreArgs<'_>) -> Result<RestoreReport, BackupError> {
    restore_with_hooks(args, None).await
}

/// The path of the marker of a switch, relative to the data directory. It exists from before the first rename of the
/// switch until after the last one. The one definition is in `ferrobase-data`, where the database open reads it.
pub use ferrobase_data::restore_marker::RESTORE_MARKER as SWITCH_MARKER;

/// What a hook of a test makes of the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchFault {
    /// The step fails: the switch rolls back.
    Fail,
    /// The rename of the step is done, and the sync of its directories fails: the switch rolls back, that rename too.
    SyncFail,
    /// The process dies at this step: no roll back, and the marker stays.
    Crash,
}

/// A hook of the tests, called after each rename of the switch with the number of renames so far (the first is 1).
pub trait SwitchHooks: Send + Sync {
    /// The fault that this step has, if any.
    fn after_step(&self, step: u32) -> Option<SwitchFault>;
}

/// [`restore`] with a hook of a test in the switch.
///
/// # Errors
/// As [`restore`].
pub async fn restore_with_hooks(
    args: RestoreArgs<'_>,
    hooks: Option<std::sync::Arc<dyn SwitchHooks>>,
) -> Result<RestoreReport, BackupError> {
    let RestoreArgs { target, set, data, replace, pre_migration, key, parts, at_ms } = args;
    // The path as the caller gave it is for the report. The work uses the resolved path: the data directory itself may
    // lie behind a link (the operator chose it), and every place below it is checked not to be one.
    let shown = data.to_path_buf();
    let (data, cut) = {
        let (data, set) = (data.to_path_buf(), set.clone());
        blocking(move || check_data_places(&data, &set, replace, pre_migration)).await?
    };
    // A rerun of a cut restore finishes from its staged copy alone. The source may have moved with the switch (the
    // pre-migration directory is inside `<data>/backups`), and the blobs were all checked before the marker was written.
    if let Some(cut) = cut {
        let staging = data.join("restore").join(set.as_str());
        let staged = {
            let (staging, set) = (staging.clone(), set.clone());
            blocking(move || read_staged_manifest(&staging, &set)).await?
        };
        if let Some(manifest) = staged {
            let (plans, extras) = plan_parts(&manifest, parts, &staging)?;
            let resume = Resume {
                data: data.clone(),
                staging,
                set: set.clone(),
                manifest,
                plans,
                extras,
                replace,
                pre_migration,
                at_ms,
                aside: cut.aside,
            };
            let hooks = hooks.clone();
            let report = blocking(move || resume_switch(resume, hooks)).await?;
            return Ok(RestoreReport { replaced: report.replaced.map(|name| shown.join("replaced").join(name)), ..report });
        }
    }
    let manifest = read_sealed_manifest(target, &set, key).await?;
    let entry_of = |name: &str| manifest.part(name).cloned().ok_or(BackupError::BadManifest);
    let (db_entry, list_entry) = (entry_of("db.sqlite")?, entry_of("blobs.txt")?);
    let list_count = list_entry.count.ok_or(BackupError::BadManifest)?;

    let staging = {
        let (data, set) = (data.clone(), set.clone());
        blocking(move || make_staging(&data, &set)).await?
    };
    let (plans, extras) = plan_parts(&manifest, parts, &staging)?;
    {
        let (staging, bytes) = (staging.clone(), manifest.to_bytes());
        blocking(move || write_staged_manifest(&staging, &bytes)).await?;
    }

    let (db_staged, list_staged) = (staging.join("db.sqlite"), staging.join("blobs.txt"));
    {
        let db_staged = db_staged.clone();
        blocking(move || remove_sidecars(&db_staged)).await?;
    }
    stage_file(target, &set, &db_entry, &db_staged).await?;
    stage_file(target, &set, &list_entry, &list_staged).await?;
    for plan in &plans {
        stage_file(target, &set, &plan.entry, &plan.staged).await?;
    }
    {
        // Read-only, before any blob: the database must be the database that the manifest names.
        let (db_staged, database_id) = (db_staged.clone(), manifest.database_id.clone());
        blocking(move || check_staged_database(&db_staged, &database_id)).await?;
    }

    let counts = restore_blobs(target, &data, &list_staged, list_count).await?;
    let blobs_missing = missing_blobs(&manifest);
    if let Some(entry) = manifest.part("missing.txt") {
        // One line for each blob that was lost before the set: the operator learns which files the rows lost.
        let staged = staging.join("missing.txt");
        stage_file(target, &set, entry, &staged).await?;
        let text = blocking(move || std::fs::read_to_string(&staged).map_err(Into::into)).await?;
        for hash in text.lines().filter(|hash| hash.len() == 64) {
            tracing::warn!(event = "backup_restore_blob_missing", hash = %hash, "backup_restore_blob_missing");
        }
    }

    let (old_id, new_id) = {
        let (db_staged, expected, database_id) = (db_staged.clone(), db_entry.clone(), manifest.database_id.clone());
        blocking(move || finish_database(&db_staged, &expected, &database_id)).await?
    };

    let outcome = {
        let args = SwitchArgs {
            data: data.clone(),
            staging: staging.clone(),
            set: set.clone(),
            plans,
            extras,
            replace,
            pre_migration,
            resume: false,
            at_ms,
            aside: None,
            hooks,
        };
        blocking(move || switch(args)).await?
    };
    let replaced = outcome.aside.map(|name| shown.join("replaced").join(name));
    {
        let (data, staging) = (data.clone(), staging.clone());
        // The restore is done. A staging directory that stays is removed by the next restore of this set.
        if blocking(move || clean_staging(&data, &staging)).await.is_err() {
            tracing::warn!(event = "backup_restore_cleanup", "backup_restore_cleanup: the staging directory could not be removed");
        }
    }
    tracing::info!(
        event = "backup_restored",
        kind = manifest.kind.as_str(),
        blobs = counts.total,
        restored = counts.restored,
        present = counts.present,
        "backup_restored"
    );
    Ok(RestoreReport {
        set,
        kind: manifest.kind,
        old_database_id: old_id,
        new_database_id: new_id,
        blobs: counts.total,
        blobs_restored: counts.restored,
        blobs_present: counts.present,
        blobs_missing,
        replaced,
        backups_moved: outcome.backups_moved,
    })
}

/// Runs blocking work on a blocking thread. A panic of the work is `Internal`, with the text of the panic in the log.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, BackupError> + Send + 'static) -> Result<T, BackupError> {
    ferrobase_spawn::spawn_blocking(work).await.map_err(|_| BackupError::Internal)?
}

fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// The error for a place that the restore refuses: it names the place, so that an operator whose `backups/` lies on another
/// disk can see why `--replace` stops.
fn unsafe_place(path: &Path) -> BackupError {
    BackupError::UnsafeData { place: path.display().to_string() }
}

/// A directory of the data directory that is a real directory (no link) or is not there yet.
fn real_dir_or_absent(path: &Path) -> Result<bool, BackupError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(unsafe_place(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// A real directory of this user that no other user can use: made (0700) when it is not there.
fn private_real_dir(path: &Path) -> Result<(), BackupError> {
    if real_dir_or_absent(path)? {
        let meta = std::fs::symlink_metadata(path)?;
        let ours = meta.uid() == nix::unistd::geteuid().as_raw();
        if !ours || meta.mode() & 0o077 != 0 {
            return Err(unsafe_place(path));
        }
        return Ok(());
    }
    DirBuilder::new().mode(0o700).create(path)?;
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Step 1: the data directory is a directory, a marker of a cut restore is of this same restore (same set, same flags),
/// `db/` is a real directory, and a database there needs `replace`. Gives the data directory and the marker of this same
/// restore when it is there (the database of a cut restore is its own, so it is no reason for `Exists`).
fn check_data_places(data: &Path, set: &SetId, replace: bool, pre_migration: bool) -> Result<(PathBuf, Option<CutRestore>), BackupError> {
    let data = std::fs::canonicalize(data)?;
    if !std::fs::metadata(&data)?.is_dir() {
        return Err(unsafe_place(&data));
    }
    // Another set or flag would not undo the cut switch: `backups/` would not go aside, or another database would meet the
    // parts of the first.
    let cut = cut_restore(&data);
    if let Some(cut) = &cut
        && (cut.set != set.as_str() || cut.replace != replace || cut.pre_migration != pre_migration)
    {
        return Err(BackupError::CutRestore { set: cut.set.clone(), replace: cut.replace, pre_migration: cut.pre_migration });
    }
    let db_dir = data.join("db");
    if cut.is_none() && real_dir_or_absent(&db_dir)? && std::fs::symlink_metadata(db_dir.join("data.sqlite")).is_ok() && !replace {
        return Err(BackupError::Exists);
    }
    Ok((data, cut))
}

/// The parts of the set that registered parts take, and the places of registered parts that the set does not hold: with
/// `replace`, such a file must not stay beside an older database.
fn plan_parts(manifest: &Manifest, parts: &BackupParts, staging: &Path) -> Result<(Vec<PartPlan>, Vec<PathBuf>), BackupError> {
    let mut plans = Vec::new();
    for entry in manifest.parts.iter().filter(|entry| entry.name.starts_with("parts/")) {
        let short = entry.name.trim_start_matches("parts/");
        let (_, source) =
            parts.iter().find(|(name, _)| *name == short).ok_or_else(|| BackupError::PartMissing { name: short.to_string() })?;
        plans.push(PartPlan { staged: staging.join(format!("part-{short}")), place: source.place().to_path_buf(), entry: entry.clone() });
    }
    let extras = parts
        .iter()
        .filter(|(name, _)| manifest.part(&format!("parts/{name}")).is_none())
        .map(|(_, source)| source.place().to_path_buf())
        .collect();
    Ok((plans, extras))
}

/// The name of the copy of the sealed manifest in the staging directory.
const STAGED_MANIFEST: &str = "manifest.json";

/// Keeps the manifest that was checked against the seal in the staging directory: a rerun of a cut restore needs it when
/// the target is not there any more. The staging directory is private to this user, as the staged files are.
fn write_staged_manifest(staging: &Path, bytes: &[u8]) -> Result<(), BackupError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(staging.join(STAGED_MANIFEST))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    sync_dir(staging)?;
    Ok(())
}

/// The manifest that an earlier run kept, or `None` when that run did not get as far. It must be the manifest of `set`.
fn read_staged_manifest(staging: &Path, set: &SetId) -> Result<Option<Manifest>, BackupError> {
    let path = staging.join(STAGED_MANIFEST);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut bytes = Vec::new();
    open_plain(&path)?.take(MANIFEST_MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let manifest = Manifest::parse(&bytes)?;
    if manifest.id == *set { Ok(Some(manifest)) } else { Err(BackupError::BadManifest) }
}

/// What a rerun of a cut restore has.
struct Resume {
    data: PathBuf,
    staging: PathBuf,
    set: SetId,
    manifest: Manifest,
    plans: Vec<PartPlan>,
    extras: Vec<PathBuf>,
    replace: bool,
    pre_migration: bool,
    at_ms: i64,
    /// The `replaced/<name>` directory of the first run, from its marker.
    aside: Option<String>,
}

/// A rerun of a cut restore: the switch finishes from the staged copy alone and never reads the target. Each blob was
/// checked before the marker was written, so none is read again. A staged part is hashed again; a part that an earlier
/// run already put in place is hashed there. The new database is checked with `integrity_check`. The report counts the
/// blobs as present: this run added none. The old files go to the `replaced/` directory of the first run (its marker
/// names it), and the report names that directory.
fn resume_switch(resume: Resume, hooks: Option<std::sync::Arc<dyn SwitchHooks>>) -> Result<RestoreReport, BackupError> {
    let Resume { data, staging, set, manifest, plans, extras, replace, pre_migration, at_ms, aside } = resume;
    let blobs = manifest.part("blobs.txt").and_then(|entry| entry.count).ok_or(BackupError::BadManifest)?;
    let mut pending = Vec::new();
    for plan in plans {
        if is_there(&plan.staged)? {
            pending.push(plan);
        } else if !staged_matches(&data.join(&plan.place), &plan.entry)? {
            return Err(BackupError::Tampered);
        }
    }
    let new_database = staging.join("newdb/data.sqlite");
    let (old_database_id, new_database_id, replaced, backups_moved) = if is_there(&new_database)? {
        let new_id = staged_database_id(&new_database)?;
        let args = SwitchArgs {
            data: data.clone(),
            staging: staging.clone(),
            set: set.clone(),
            plans: pending,
            extras,
            replace,
            pre_migration,
            resume: true,
            at_ms,
            aside,
            hooks,
        };
        let outcome = switch(args)?;
        (manifest.database_id.clone(), new_id, outcome.aside, outcome.backups_moved)
    } else {
        // Every rename is done: only the marker is left.
        let restore_dir = data.join("restore");
        remove_marker(&restore_dir.join("switching"), &restore_dir)?;
        let backups_moved = match &aside {
            Some(name) => is_there(&data.join("replaced").join(name).join("backups"))?,
            None => false,
        };
        (
            manifest.database_id.clone(),
            staged_database_id(&data.join("db/data.sqlite"))?,
            aside.map(std::ffi::OsString::from),
            backups_moved,
        )
    };
    if clean_staging(&data, &staging).is_err() {
        tracing::warn!(event = "backup_restore_cleanup", "backup_restore_cleanup: the staging directory could not be removed");
    }
    tracing::info!(event = "backup_restored", kind = manifest.kind.as_str(), blobs, resumed = true, "backup_restored");
    Ok(RestoreReport {
        set,
        kind: manifest.kind,
        old_database_id,
        new_database_id,
        blobs,
        blobs_restored: 0,
        blobs_present: blobs,
        blobs_missing: missing_blobs(&manifest),
        replaced: replaced.map(PathBuf::from),
        backups_moved,
    })
}

/// The count of blobs that `missing.txt` of the set lists: each line is a 64-character hash and a newline, and the manifest
/// holds the length of the file under the seal.
#[must_use]
pub fn missing_blobs(manifest: &Manifest) -> u64 {
    manifest.part("missing.txt").map_or(0, |entry| entry.bytes / 65)
}

/// The database id of a database file that passes `integrity_check`, read through a read-only open.
fn staged_database_id(path: &Path) -> Result<String, BackupError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = ferrobase_data::connection::open_with_flags(path, flags).map_err(sqlite_error)?;
    check_integrity(&conn)?;
    read_database_id(&conn)
}

/// Step 3: `<data>/restore/<set>/`, private, kept between runs.
fn make_staging(data: &Path, set: &SetId) -> Result<PathBuf, BackupError> {
    let restore_dir = data.join("restore");
    private_real_dir(&restore_dir)?;
    let staging = restore_dir.join(set.as_str());
    private_real_dir(&staging)?;
    Ok(staging)
}

/// The files that SQLite makes beside a database. A leftover of an earlier run must never be applied to a database of the
/// set. The path is inside the staging directory.
fn remove_sidecars(database: &Path) -> Result<(), BackupError> {
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut name = database.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::remove_file(PathBuf::from(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Whether a staged file is a plain file with the size and the SHA-256 of its entry (a link is not).
fn staged_matches(path: &Path, entry: &PartEntry) -> Result<bool, BackupError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == entry.bytes => {
            let (length, hash) = hash_file(path)?;
            Ok(length == entry.bytes && hash == entry.sha256)
        }
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Removes a staged file or a link in its place (a link is removed, never followed). A missing file is no error.
fn remove_staged(path: &Path) -> Result<(), BackupError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Step 4 of the file: a staged file that has its entry's size and hash stays; else the file is read from the set again,
/// and the bytes that come must have them.
async fn stage_file(target: &dyn Target, set: &SetId, entry: &PartEntry, path: &Path) -> Result<(), BackupError> {
    let (check_path, check_entry) = (path.to_path_buf(), entry.clone());
    if blocking(move || staged_matches(&check_path, &check_entry)).await? {
        return Ok(());
    }
    let clear = path.to_path_buf();
    blocking(move || remove_staged(&clear)).await?;
    let got = target.get_set_file(set, &entry.name, path, entry.bytes).await;
    let outcome = match got {
        Ok((hash, length)) if hash == entry.sha256 && length == entry.bytes => return Ok(()),
        Ok(_) | Err(BackupError::TooLarge) => BackupError::Tampered,
        Err(error) => error,
    };
    // A file that did not check must not stay as if it did: the next run checks the hash again, so this is best effort.
    let clear = path.to_path_buf();
    let _ = blocking(move || remove_staged(&clear)).await;
    Err(outcome)
}

/// Step 5: the staged database passes `integrity_check`, and its `_meta('database_id')` is the id of the manifest. A
/// database with no id is not a database of Ferrobase, so the set is refused (`BadManifest`).
fn check_staged_database(path: &Path, database_id: &str) -> Result<(), BackupError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = ferrobase_data::connection::open_with_flags(path, flags).map_err(sqlite_error)?;
    check_integrity(&conn)?;
    let stored: i64 =
        conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |row| row.get(0)).map_err(|_| BackupError::BadManifest)?;
    if format!("{:016x}", stored.cast_unsigned()) == database_id { Ok(()) } else { Err(BackupError::BadManifest) }
}

struct BlobCounts {
    total: u64,
    restored: u64,
    present: u64,
}

/// A reader of the list of blobs: one line is 64 lower-case hex characters and a newline, and the lines are in strict
/// order. At most one line is in memory.
struct ListReader {
    reader: BufReader<File>,
    previous: Option<String>,
}

impl ListReader {
    fn open(path: &Path) -> Result<ListReader, BackupError> {
        let file = open_plain(path)?;
        Ok(ListReader { reader: BufReader::with_capacity(64 * 1024, file), previous: None })
    }

    /// The next hashes, at most `LIST_PAGE`; an empty page is the end.
    fn page(mut self) -> Result<(ListReader, Vec<String>), BackupError> {
        let mut page = Vec::new();
        while page.len() < LIST_PAGE {
            let mut line = Vec::with_capacity(65);
            let read = (&mut self.reader).take(65).read_until(b'\n', &mut line)?;
            if read == 0 {
                break;
            }
            if line.len() != 65 || line.last() != Some(&b'\n') {
                return Err(BackupError::BadManifest);
            }
            line.pop();
            let hash = String::from_utf8(line).map_err(|_| BackupError::BadManifest)?;
            let in_order = self.previous.as_deref().is_none_or(|previous| hash.as_str() > previous);
            if !is_lower_hex(&hash, 64) || !in_order {
                return Err(BackupError::BadManifest);
            }
            self.previous = Some(hash.clone());
            page.push(hash);
        }
        Ok((self, page))
    }
}

/// The count of the lines of a list that is in form and in order.
async fn check_list(path: &Path, count: u64) -> Result<(), BackupError> {
    let list_path = path.to_path_buf();
    let mut reader = blocking(move || ListReader::open(&list_path)).await?;
    let mut seen = 0_u64;
    loop {
        let (next, page) = blocking(move || reader.page()).await?;
        reader = next;
        if page.is_empty() {
            break;
        }
        seen += page.len() as u64;
    }
    if seen == count { Ok(()) } else { Err(BackupError::BadManifest) }
}

/// Step 6: each blob of the list goes into `<data>/files`, checked by its hash.
async fn restore_blobs(target: &dyn Target, data: &Path, list: &Path, count: u64) -> Result<BlobCounts, BackupError> {
    // The whole list is checked before the first blob is read: a bad list adds no blob.
    check_list(list, count).await?;
    let files = data.join("files");
    let store_root = files.clone();
    let blobs = blocking(move || {
        for dir in [store_root.clone(), store_root.join("sha256"), store_root.join("tmp")] {
            real_dir_or_absent(&dir)?;
        }
        LocalBlobs::at(&store_root).map_err(|error| BackupError::Store(error.kind()))
    })
    .await?;
    let mut counts = BlobCounts { total: 0, restored: 0, present: 0 };
    if count == 0 {
        return Ok(counts);
    }
    let list_path = list.to_path_buf();
    let mut reader = blocking(move || ListReader::open(&list_path)).await?;
    loop {
        let (next, page) = blocking(move || reader.page()).await?;
        reader = next;
        if page.is_empty() {
            break;
        }
        for hash in page {
            counts.total += 1;
            if restore_blob(target, &blobs, &files, &hash).await? {
                counts.restored += 1;
            } else {
                counts.present += 1;
            }
        }
    }
    Ok(counts)
}

/// Whether the local store has the blob. The directories of the blob must be real directories; a link is refused.
fn blob_is_present(files: &Path, hash: &str) -> Result<bool, BackupError> {
    let first = files.join("sha256").join(&hash[0..2]);
    let second = first.join(&hash[2..4]);
    real_dir_or_absent(&first)?;
    real_dir_or_absent(&second)?;
    match std::fs::symlink_metadata(second.join(hash)) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(unsafe_place(&second.join(hash))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Gives `true` for a blob that was added, `false` for one that the store had.
async fn restore_blob(target: &dyn Target, blobs: &LocalBlobs, files: &Path, hash: &str) -> Result<bool, BackupError> {
    let (check_files, check_hash) = (files.to_path_buf(), hash.to_string());
    if blocking(move || blob_is_present(&check_files, &check_hash)).await? {
        return Ok(false);
    }
    let store_error = |error: std::io::Error| BackupError::Store(error.kind());
    // The guard removes the temp file of `files/tmp` on each error path.
    let (temp, file) = blobs.temp().await.map_err(store_error)?;
    drop(file);
    let temp_path = temp.path().ok_or(BackupError::Io(ErrorKind::Other))?.to_path_buf();
    // The target makes its output itself (`create_new`), so the empty file of the guard goes first. The path is in `files/tmp`.
    blocking(move || remove_staged(&temp_path)).await?;
    let temp_path = temp.path().ok_or(BackupError::Io(ErrorKind::Other))?.to_path_buf();
    let missing = |error: BackupError| match error {
        BackupError::Io(ErrorKind::NotFound) | BackupError::S3 { code: "not_found", .. } => {
            BackupError::BlobMissing { hash12: hash12(hash) }
        }
        other => other,
    };
    let (got, _) = target.pool_get(hash, &temp_path, MAX_BLOB_BYTES).await.map_err(missing)?;
    if got != hash {
        return Err(BackupError::BlobCorrupt { hash12: hash12(hash) });
    }
    blobs.put(hash, temp).await.map_err(store_error)?;
    Ok(true)
}

/// Step 7: the staged database gets a new id and a new backup owner id, loses its `_file_store` row, has the journal mode
/// `DELETE`, is checked again and is synced. Gives the old and the new database id.
fn finish_database(path: &Path, expected: &PartEntry, database_id: &str) -> Result<(String, String), BackupError> {
    // The bytes have been in the staging directory for the time of the blobs: they must still be the bytes of the set.
    if !staged_matches(path, expected)? {
        return Err(BackupError::Tampered);
    }
    remove_sidecars(path)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn = ferrobase_data::connection::open_with_flags(path, flags).map_err(sqlite_error)?;
    let (old, new) = replace_database_id(&mut conn).map_err(|error| match error {
        DatabaseIdError::Storage(error) => sqlite_error(error),
        _ => BackupError::Random,
    })?;
    if format!("{old:016x}") != database_id {
        return Err(BackupError::BadManifest);
    }
    // The restored deployment is a new owner: the targets of the deployment that made the set refuse it, so it needs a
    // new backup.dir or prefix, and it can never prune or add to the sets of the old one.
    replace_backup_owner_id(&conn).map_err(|error| match error {
        BackupOwnerError::Storage(error) => sqlite_error(error),
        BackupOwnerError::Random(_) => BackupError::Random,
        _ => BackupError::Internal,
    })?;
    // Blobs are local now: no row means `local`. A database that never made the table has nothing to clear.
    let has_table: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_file_store')", [], |row| row.get(0))
        .map_err(sqlite_error)?;
    if has_table {
        conn.execute("DELETE FROM _file_store", []).map_err(sqlite_error)?;
    }
    conn.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get::<_, String>(0)).map_err(sqlite_error)?;
    check_integrity(&conn)?;
    conn.close().map_err(|(_, error)| sqlite_error(error))?;
    File::open(path)?.sync_all()?;
    Ok((format!("{old:016x}"), format!("{new:016x}")))
}

/// The directory `<data>/replaced/<time>[-n]/`, made when the first thing moves into it.
struct Aside {
    data: PathBuf,
    at_ms: i64,
    dir: Option<PathBuf>,
}

impl Aside {
    fn dir(&mut self) -> Result<&Path, BackupError> {
        if self.dir.is_none() {
            let root = self.data.join("replaced");
            private_real_dir(&root)?;
            let stamp = stamp_of(self.at_ms)?;
            for attempt in 1_u32..=1000 {
                let name = if attempt == 1 { stamp.clone() } else { format!("{stamp}-{attempt}") };
                match DirBuilder::new().mode(0o700).create(root.join(&name)) {
                    Ok(()) => {
                        sync_dir(&root)?;
                        self.dir = Some(root.join(name));
                        break;
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        self.dir.as_deref().ok_or(BackupError::Io(ErrorKind::AlreadyExists))
    }
}

/// Renames a file or a directory and syncs the directories on both sides.
fn rename_synced(from: &Path, to: &Path) -> Result<(), BackupError> {
    std::fs::rename(from, to)?;
    sync_parents(from, to)
}

/// Syncs the directories on both sides of a rename.
fn sync_parents(from: &Path, to: &Path) -> Result<(), BackupError> {
    for path in [from, to] {
        if let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

/// Makes each directory of `relative` below `base` (0700), and refuses a link or a file on the way. Gives the directory of
/// the file.
fn make_parents(base: &Path, relative: &Path) -> Result<PathBuf, BackupError> {
    let mut current = base.to_path_buf();
    if let Some(parent) = relative.parent() {
        for segment in parent.components() {
            current.push(segment);
            if !real_dir_or_absent(&current)? {
                DirBuilder::new().mode(0o700).create(&current)?;
                if let Some(above) = current.parent() {
                    sync_dir(above)?;
                }
            }
        }
    }
    Ok(current)
}

/// Whether something (a file, a directory or a link) is at `path`.
fn is_there(path: &Path) -> Result<bool, BackupError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Whether `path` is on the device `dev`.
fn on_device(path: &Path, dev: u64) -> Result<(), BackupError> {
    if std::fs::symlink_metadata(path)?.dev() == dev { Ok(()) } else { Err(unsafe_place(path)) }
}

/// The check of one destination of the switch, before the first rename: no link in any directory of the way, each
/// directory that exists is a real directory on the device of the data directory, and the destination itself is absent
/// or a plain file on that device. A directory that does not exist yet is made by the switch below one that passed.
fn check_destination(data: &Path, place: &Path, dev: u64) -> Result<(), BackupError> {
    let mut current = data.to_path_buf();
    if let Some(parent) = place.parent() {
        for segment in parent.components() {
            current.push(segment);
            if !real_dir_or_absent(&current)? {
                return Ok(());
            }
            on_device(&current, dev)?;
        }
    }
    let destination = data.join(place);
    match std::fs::symlink_metadata(&destination) {
        Ok(meta) if meta.is_file() && meta.dev() == dev => Ok(()),
        Ok(_) => Err(unsafe_place(&destination)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// What the switch needs from the restore.
struct SwitchArgs {
    data: PathBuf,
    staging: PathBuf,
    set: SetId,
    plans: Vec<PartPlan>,
    /// The places of registered parts that the set does not hold.
    extras: Vec<PathBuf>,
    replace: bool,
    pre_migration: bool,
    /// A rerun of a cut switch: the new database is already made in the staging directory, and a step that is done stays
    /// done.
    resume: bool,
    at_ms: i64,
    /// The `replaced/<name>` directory of a cut run (from its marker): a rerun moves the rest of the old files there.
    aside: Option<String>,
    hooks: Option<std::sync::Arc<dyn SwitchHooks>>,
}

/// What the switch moved.
struct SwitchOutcome {
    /// The name of the `replaced/<name>` directory, when something moved into it.
    aside: Option<std::ffi::OsString>,
    backups_moved: bool,
}

/// One rename of the switch. `place` is the part place whose directories the rename needs below the data directory.
struct Move {
    from: PathBuf,
    to: PathBuf,
    place: Option<PathBuf>,
}

/// Writes the marker of the switch (0600, synced with its directory): a start of the server on this data directory is
/// refused while it exists. It names the `replaced/<aside>` directory of this run, for a rerun.
fn write_marker(restore_dir: &Path, set: &SetId, replace: bool, pre_migration: bool, aside: Option<&str>) -> Result<PathBuf, BackupError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = restore_dir.join("switching");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&path)?;
    file.write_all(CutRestore::render_with_aside(set.as_str(), replace, pre_migration, aside).as_bytes())?;
    file.sync_all()?;
    sync_dir(restore_dir)?;
    Ok(path)
}

/// Puts back each rename that is done, last first. Gives whether each one went back.
fn roll_back(done: &[&Move]) -> bool {
    let mut all_back = true;
    for step in done.iter().rev() {
        if rename_synced(&step.to, &step.from).is_err() {
            all_back = false;
        }
    }
    all_back
}

/// Step 8: the switch. Every destination is checked before the first rename. The order of the renames: the old `db/`, the
/// old `backups/`, the old files of the parts, the new files of the parts, and last the new `db/`. A marker file is
/// there from before the first rename to after the last. An error rolls back the renames that are done.
///
/// `backups/` goes aside with and without `replace`: its owner records and sets belong to the deployment that made them,
/// and the restored database has a new backup owner id, so a `backups/` that stays would refuse the restored deployment.
fn switch(args: SwitchArgs) -> Result<SwitchOutcome, BackupError> {
    let SwitchArgs { data, staging, set, plans, extras, replace, pre_migration, resume, at_ms, aside, hooks } = args;
    // The parts have been in the staging directory for the time of the blobs: they must still be the bytes of the set.
    for plan in &plans {
        if !staged_matches(&plan.staged, &plan.entry)? {
            return Err(BackupError::Tampered);
        }
    }

    // Phase 1: look at every place. Nothing is changed.
    let dev = std::fs::metadata(&data)?.dev();
    on_device(&staging, dev)?;
    let db_dir = data.join("db");
    let db_exists = real_dir_or_absent(&db_dir)?;
    if db_exists {
        on_device(&db_dir, dev)?;
    }
    if db_exists && is_there(&db_dir.join("data.sqlite"))? && !replace {
        return Err(BackupError::Exists);
    }
    let backups_dir = data.join("backups");
    let backups_exist = real_dir_or_absent(&backups_dir)?;
    if backups_exist {
        on_device(&backups_dir, dev)?;
    }
    if real_dir_or_absent(&data.join("replaced"))? {
        on_device(&data.join("replaced"), dev)?;
    }
    let mut old_places: Vec<&PathBuf> = plans.iter().map(|plan| &plan.place).collect();
    if replace {
        old_places.extend(extras.iter());
    }
    let mut old_parts = Vec::new();
    for place in old_places {
        check_destination(&data, place, dev)?;
        if is_there(&data.join(place))? {
            old_parts.push(place);
        }
    }
    let mut sidecars = Vec::new();
    if db_exists && !replace {
        for suffix in ["-journal", "-wal", "-shm"] {
            let name = format!("data.sqlite{suffix}");
            if is_there(&db_dir.join(&name))? {
                sidecars.push(name);
            }
        }
    }

    // Phase 2: the new `db/` is made whole in the staging directory, and the `replaced` directory is made. Neither is a
    // change of the data that the server uses.
    let new_db = staging.join("newdb");
    if !resume {
        if is_there(&new_db)? {
            std::fs::remove_dir_all(&new_db)?;
        }
        DirBuilder::new().mode(0o700).create(&new_db)?;
        rename_synced(&staging.join("db.sqlite"), &new_db.join("data.sqlite"))?;
    }

    let moves_aside = (db_exists && replace) || backups_exist || !sidecars.is_empty() || !old_parts.is_empty();
    // A rerun uses the directory of the first run (the name passed the form check of the marker).
    let first_dir = aside.map(|name| data.join("replaced").join(name));
    if let Some(dir) = &first_dir {
        private_real_dir(&data.join("replaced"))?;
        private_real_dir(dir)?;
    }
    let first_backups = match &first_dir {
        Some(dir) => is_there(&dir.join("backups"))?,
        None => false,
    };
    let mut aside = Aside { data: data.clone(), at_ms, dir: first_dir };
    let mut moves = Vec::new();
    if moves_aside {
        let aside_dir = aside.dir()?.to_path_buf();
        on_device(&aside_dir, dev)?;
        if db_exists && replace {
            moves.push(Move { from: db_dir.clone(), to: aside_dir.join("db"), place: None });
        }
        if !sidecars.is_empty() {
            let moved_dir = aside_dir.join("db");
            private_real_dir(&moved_dir)?;
            for name in &sidecars {
                moves.push(Move { from: db_dir.join(name), to: moved_dir.join(name), place: None });
            }
        }
        if backups_exist {
            moves.push(Move { from: backups_dir.clone(), to: aside_dir.join("backups"), place: None });
        }
        for place in old_parts {
            let moved_parent = make_parents(&aside_dir, place)?;
            let file_name = place.file_name().ok_or_else(|| unsafe_place(place))?;
            moves.push(Move { from: data.join(place), to: moved_parent.join(file_name), place: None });
        }
    }
    for plan in &plans {
        let file_name = plan.place.file_name().ok_or_else(|| unsafe_place(&plan.place))?;
        let parent = plan.place.parent().map_or_else(|| data.clone(), |parent| data.join(parent));
        moves.push(Move { from: plan.staged.clone(), to: parent.join(file_name), place: Some(plan.place.clone()) });
    }
    // The database goes last: until here the data directory has no new database.
    if db_exists && !replace {
        moves.push(Move { from: new_db.join("data.sqlite"), to: db_dir.join("data.sqlite"), place: None });
    } else {
        moves.push(Move { from: new_db.clone(), to: db_dir.clone(), place: None });
    }

    // Phase 3: the renames, with the marker around them.
    let restore_dir = data.join("restore");
    let aside_name = aside.dir.as_ref().and_then(|dir| dir.file_name()).and_then(std::ffi::OsStr::to_str).map(str::to_string);
    let marker = write_marker(&restore_dir, &set, replace, pre_migration, aside_name.as_deref())?;
    let mut done: Vec<&Move> = Vec::new();
    let mut failure = None;
    for (index, step) in moves.iter().enumerate() {
        if let Some(place) = &step.place
            && let Err(error) = make_parents(&data, place)
        {
            failure = Some(error);
            break;
        }
        if let Err(error) = std::fs::rename(&step.from, &step.to) {
            failure = Some(error.into());
            break;
        }
        // A rename that is done goes into the list before its sync: when the sync fails, the roll back must still put
        // this rename back, or the data directory would be left in between with the marker removed.
        done.push(step);
        let step_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let fault = hooks.as_ref().and_then(|hooks| hooks.after_step(step_number));
        if fault == Some(SwitchFault::Crash) {
            // A crash leaves everything as it is, marker included.
            return Err(BackupError::Io(ErrorKind::Other));
        }
        let synced =
            if fault == Some(SwitchFault::SyncFail) { Err(BackupError::Io(ErrorKind::Other)) } else { sync_parents(&step.from, &step.to) };
        if let Err(error) = synced {
            failure = Some(error);
            break;
        }
        if fault == Some(SwitchFault::Fail) {
            failure = Some(BackupError::Io(ErrorKind::Other));
            break;
        }
    }
    if let Some(error) = failure {
        // The marker stays when a rename could not be put back, or the put back could not be confirmed: the data
        // directory is then in between.
        if roll_back(&done) {
            remove_marker(&marker, &restore_dir)?;
        }
        return Err(error);
    }
    remove_marker(&marker, &restore_dir)?;
    Ok(SwitchOutcome {
        aside: aside.dir.and_then(|dir| dir.file_name().map(std::ffi::OsStr::to_os_string)),
        backups_moved: backups_exist || first_backups,
    })
}

/// Removes the marker of the switch, and syncs its directory.
fn remove_marker(marker: &Path, restore_dir: &Path) -> Result<(), BackupError> {
    std::fs::remove_file(marker)?;
    sync_dir(restore_dir)?;
    Ok(())
}

/// Step 9: the staging directory goes, and `<data>/restore` goes when nothing else is in it.
fn clean_staging(data: &Path, staging: &Path) -> Result<(), BackupError> {
    std::fs::remove_dir_all(staging)?;
    let restore_dir = data.join("restore");
    match std::fs::remove_dir(&restore_dir) {
        Ok(()) => {}
        // Another set is staged there.
        Err(error) if matches!(error.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::NotFound) => {}
        Err(error) => return Err(error.into()),
    }
    sync_dir(data)?;
    Ok(())
}
