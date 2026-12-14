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
//! 6. Only then the staged database gets a new database id, loses its `_file_store` row, and is synced.
//! 7. The switch: the old `db/` and the old part files go to `<data>/replaced/<time>/` (never deleted), then the parts
//!    and last the database are renamed into place. Everything is on one file system, so each step is a rename.
//!
//! The restore only reads the target. It removes files only inside `<data>/restore/` (its staging directory, and that
//! directory when it is empty) and `<data>/files/tmp/` (its own temp files). A link in the data directory or in the staging
//! directory is never followed.

use crate::BackupError;
use crate::copy::{check_integrity, sqlite_error};
use crate::key::BackupKey;
use crate::manifest::{Kind, PartEntry, SetId, is_lower_hex, stamp_of};
use crate::parts::BackupParts;
use crate::prune::read_sealed_manifest;
use crate::target::{Target, hash_file, open_plain};
use crate::writer::hash12;
use ferrobase_data::files::LocalBlobs;
use ferrobase_data::{DatabaseIdError, replace_database_id};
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
starts again with a new key. It loses each TOTP enrolment and recovery code, each provider secret, each stored \
configuration secret (the table _secrets), and it ends each session.";

/// What a restore says about the backup target (ruling 18): the old target belongs to the old database id.
pub const OLD_TARGET_NOTICE: &str = "The restored database has a new database id. The backup directory or prefix that holds the old sets belongs to the old \
id, so the restored deployment cannot use it. Give the restored deployment a new backup.dir or backup.s3.prefix.";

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
    /// The directory where the old `db/` and parts went (`--replace`), if any.
    pub replaced: Option<PathBuf>,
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
    let RestoreArgs { target, set, data, replace, key, parts, at_ms } = args;
    // The path as the caller gave it is for the report. The work uses the resolved path: the data directory itself may
    // lie behind a link (the operator chose it), and every place below it is checked not to be one.
    let shown = data.to_path_buf();
    let data = {
        let data = data.to_path_buf();
        blocking(move || check_data_places(&data, replace)).await?
    };
    let manifest = read_sealed_manifest(target, &set, key).await?;
    let entry_of = |name: &str| manifest.part(name).cloned().ok_or(BackupError::BadManifest);
    let (db_entry, list_entry) = (entry_of("db.sqlite")?, entry_of("blobs.txt")?);
    let list_count = list_entry.count.ok_or(BackupError::BadManifest)?;

    let staging = {
        let (data, set) = (data.clone(), set.clone());
        blocking(move || make_staging(&data, &set)).await?
    };
    let mut plans = Vec::new();
    for entry in manifest.parts.iter().filter(|entry| entry.name.starts_with("parts/")) {
        let short = entry.name.trim_start_matches("parts/");
        let (_, source) =
            parts.iter().find(|(name, _)| *name == short).ok_or_else(|| BackupError::PartMissing { name: short.to_string() })?;
        plans.push(PartPlan { staged: staging.join(format!("part-{short}")), place: source.place().to_path_buf(), entry: entry.clone() });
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
        let db_staged = db_staged.clone();
        blocking(move || check_staged_database(&db_staged)).await?;
    }

    let counts = restore_blobs(target, &data, &list_staged, list_count).await?;

    let (old_id, new_id) = {
        let (db_staged, expected) = (db_staged.clone(), db_entry.clone());
        blocking(move || finish_database(&db_staged, &expected)).await?
    };
    if old_id != manifest.database_id {
        return Err(BackupError::BadManifest);
    }

    let replaced = {
        let (data, staging, plans_for_switch) = (data.clone(), staging.clone(), plans);
        blocking(move || switch(&data, &staging, &plans_for_switch, replace, at_ms)).await?
    };
    let replaced = replaced.map(|name| shown.join("replaced").join(name));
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
        replaced,
    })
}

/// Runs blocking work on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, BackupError> + Send + 'static) -> Result<T, BackupError> {
    tokio::task::spawn_blocking(work).await.map_err(|_| BackupError::Io(ErrorKind::Other))?
}

fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// A directory of the data directory that is a real directory (no link) or is not there yet.
fn real_dir_or_absent(path: &Path) -> Result<bool, BackupError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(BackupError::UnsafeData),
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
            return Err(BackupError::UnsafeData);
        }
        return Ok(());
    }
    DirBuilder::new().mode(0o700).create(path)?;
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Step 1: the data directory is a directory, `db/` is a real directory, and a database there needs `replace`.
fn check_data_places(data: &Path, replace: bool) -> Result<PathBuf, BackupError> {
    let data = std::fs::canonicalize(data)?;
    if !std::fs::metadata(&data)?.is_dir() {
        return Err(BackupError::UnsafeData);
    }
    let db_dir = data.join("db");
    if real_dir_or_absent(&db_dir)? && std::fs::symlink_metadata(db_dir.join("data.sqlite")).is_ok() && !replace {
        return Err(BackupError::Exists);
    }
    Ok(data)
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

/// Step 5: the staged database passes `integrity_check`.
fn check_staged_database(path: &Path) -> Result<(), BackupError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = ferrobase_data::connection::open_with_flags(path, flags).map_err(sqlite_error)?;
    check_integrity(&conn)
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
        Ok(_) => Err(BackupError::UnsafeData),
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

/// Step 7: the staged database gets a new id, loses its `_file_store` row, has the journal mode `DELETE`, is checked
/// again and is synced. Gives the old and the new database id.
fn finish_database(path: &Path, expected: &PartEntry) -> Result<(String, String), BackupError> {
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

/// Step 8: the switch. Gives the name of the `replaced/<name>` directory when something moved into it.
fn switch(data: &Path, staging: &Path, plans: &[PartPlan], replace: bool, at_ms: i64) -> Result<Option<std::ffi::OsString>, BackupError> {
    // The parts have been in the staging directory for the time of the blobs: they must still be the bytes of the set.
    for plan in plans {
        if !staged_matches(&plan.staged, &plan.entry)? {
            return Err(BackupError::Tampered);
        }
    }
    // The new `db/` is made whole in the staging directory first.
    let new_db = staging.join("newdb");
    if is_there(&new_db)? {
        std::fs::remove_dir_all(&new_db)?;
    }
    DirBuilder::new().mode(0o700).create(&new_db)?;
    rename_synced(&staging.join("db.sqlite"), &new_db.join("data.sqlite"))?;

    let mut aside = Aside { data: data.to_path_buf(), at_ms, dir: None };
    let db_dir = data.join("db");
    let db_exists = real_dir_or_absent(&db_dir)?;
    if db_exists && is_there(&db_dir.join("data.sqlite"))? && !replace {
        return Err(BackupError::Exists);
    }
    if db_exists && replace {
        let moved = aside.dir()?.join("db");
        rename_synced(&db_dir, &moved)?;
    } else if db_exists {
        // No database, but a journal or a log of one: SQLite would apply it to the new file, so it goes aside.
        for suffix in ["-journal", "-wal", "-shm"] {
            let old = db_dir.join(format!("data.sqlite{suffix}"));
            if is_there(&old)? {
                let moved_dir = aside.dir()?.join("db");
                private_real_dir(&moved_dir)?;
                rename_synced(&old, &moved_dir.join(format!("data.sqlite{suffix}")))?;
            }
        }
    }
    for plan in plans {
        let destination = data.join(&plan.place);
        if is_there(&destination)? {
            let moved = aside.dir()?.to_path_buf();
            let moved_parent = make_parents(&moved, &plan.place)?;
            let file_name = plan.place.file_name().ok_or(BackupError::UnsafeData)?;
            rename_synced(&destination, &moved_parent.join(file_name))?;
        }
    }
    for plan in plans {
        let parent = make_parents(data, &plan.place)?;
        let file_name = plan.place.file_name().ok_or(BackupError::UnsafeData)?;
        rename_synced(&plan.staged, &parent.join(file_name))?;
    }
    // The database goes last: until here the data directory has no new database.
    if is_there(&db_dir)? {
        rename_synced(&new_db.join("data.sqlite"), &db_dir.join("data.sqlite"))?;
    } else {
        rename_synced(&new_db, &db_dir)?;
    }
    Ok(aside.dir.and_then(|dir| dir.file_name().map(std::ffi::OsStr::to_os_string)))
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
