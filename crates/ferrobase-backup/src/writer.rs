//! The set writer (ruling 9 of the plan).
//!
//! A set counts only when its seal exists, and the seal is written last: after the database copy (checked by
//! `integrity_check`), each blob (checked by its SHA-256), each part, `blobs.txt` and the manifest. A set that stops on an
//! error stays with no seal, and its work files go. The writer never walks the data directory: a set holds the database
//! (by the online copy), the blobs that the copy names, and the files of the registered parts.

use crate::BackupError;
use crate::copy::{SystemPacer, copy_database, open_source};
use crate::manifest::{Kind, Manifest, PartEntry, SetId, is_lower_hex, seal_text};
use crate::parts::BackupParts;
use crate::target::{FileSum, Target, claim_owner, create_private, hash_file};
use data_encoding::HEXLOWER;
use ferrobase_data::files::{BLOB_PAGE_MAX, Files, blob_page_on};
use sha2::{Digest as _, Sha256};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

/// What a set copies besides the database (ruling 14).
pub struct SetSource<'a> {
    /// The connection of the copy (its own, from `copy::open_source`, ruling 6). Owned: the copy moves it to a blocking
    /// thread.
    pub database: rusqlite::Connection,
    /// The files service: its store gives the blobs; `None` for a database-only set.
    pub files: Option<&'a Files>,
    /// The registered parts.
    pub parts: &'a BackupParts,
    /// The kind of the set.
    pub kind: Kind,
    /// The time of the set, in ms since the epoch.
    pub at_ms: i64,
    /// The version of the binary.
    pub binary: &'a str,
    /// The schema version that the server serves.
    pub schema_version: Option<&'a str>,
    /// The check value of the backup key that the caller holds, or `None`. The manifest takes the check value from the
    /// target; a value that is not the check value of the target's key stops the set with `WrongKey`.
    pub key_check: Option<String>,
    /// The backup owner id of the deployment (`_meta('backup_owner_id')`, 32 lower-case hex characters): the owner that
    /// the target must have. The caller makes it on the writer before the set.
    pub owner: &'a str,
}

/// What a set did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetReport {
    /// The id of the set.
    pub set: SetId,
    /// The bytes of the files of the set, with the manifest, without the pool blobs.
    pub bytes: u64,
    /// The blobs that the set names.
    pub blobs: u64,
    /// The blobs that the set copied to the pool.
    pub blobs_copied: u64,
    /// The blobs that the pool had.
    pub blobs_present: u64,
}

/// The work files of a set. Each one that is still tracked is removed when the value drops, so each error path leaves the
/// work directory as it was.
#[derive(Default)]
pub(crate) struct WorkFiles(Vec<PathBuf>);

impl WorkFiles {
    /// Tracks `path` before the file is made; gives it back.
    pub(crate) fn track(&mut self, path: PathBuf) -> PathBuf {
        self.0.push(path.clone());
        path
    }

    /// Removes the file now.
    pub(crate) fn remove(&mut self, path: &Path) {
        // The file may be gone already; a leftover is removed at the next open of the target.
        let _ = std::fs::remove_file(path);
        self.0.retain(|tracked| tracked != path);
    }
}

impl Drop for WorkFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            // The file may be gone already; a leftover is removed at the next open of the target.
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The bytes of a manifest that this crate reads back: a manifest that `Manifest::parse` refuses is never stored.
pub(crate) fn checked_manifest_bytes(manifest: &Manifest) -> Result<Vec<u8>, BackupError> {
    let bytes = manifest.to_bytes();
    Manifest::parse(&bytes)?;
    Ok(bytes)
}

/// The facts of the list of blobs of a set.
struct BlobList {
    bytes: u64,
    sha256: String,
    count: u64,
}

pub(crate) fn hash12(hash: &str) -> String {
    hash.chars().take(12).collect()
}

fn is_hash(text: &str) -> bool {
    is_lower_hex(text, 64)
}

fn sqlite_error(error: &rusqlite::Error) -> BackupError {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => BackupError::Sqlite(failure.extended_code),
        _ => BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR),
    }
}

fn join_error<T>(joined: Result<Result<T, BackupError>, tokio::task::JoinError>) -> Result<T, BackupError> {
    joined.map_err(|_| BackupError::Io(ErrorKind::Other))?
}

fn check_stop(cancel: &AtomicBool) -> Result<(), BackupError> {
    if cancel.load(Ordering::SeqCst) { Err(BackupError::Cancelled) } else { Ok(()) }
}

/// Writes the sorted list of the hashes that the COPY names, one per line, from pages of the query of
/// `FilesOp::BlobPage`. Each page must come in order after the last hash.
fn list_blobs(copy: &Path, out: &Path) -> Result<BlobList, BackupError> {
    let conn = open_source(copy)?;
    let mut file = create_private(out)?;
    let mut hasher = Sha256::new();
    let (mut bytes, mut count) = (0_u64, 0_u64);
    let mut last: Option<String> = None;
    loop {
        let page = blob_page_on(&conn, last.as_deref(), BLOB_PAGE_MAX).map_err(|error| sqlite_error(&error))?;
        if page.is_empty() {
            break;
        }
        let mut line = String::new();
        for hash in page {
            let in_order = last.as_deref().is_none_or(|before| hash.as_str() > before);
            if !is_hash(&hash) || !in_order {
                return Err(BackupError::BadName);
            }
            line.clear();
            line.push_str(&hash);
            line.push('\n');
            hasher.update(line.as_bytes());
            file.write_all(line.as_bytes())?;
            bytes += line.len() as u64;
            count += 1;
            last = Some(hash);
        }
    }
    file.sync_all()?;
    Ok(BlobList { bytes, sha256: HEXLOWER.encode(&hasher.finalize()), count })
}

/// Makes one set on `target` (ruling 9). The database copy runs on a blocking thread.
///
/// # Errors
/// Each error of a set (`Cancelled`, `Busy`, `Integrity`, `Sqlite`, `BlobMissing`, `BlobCorrupt`, `PartFailed`, `Store`,
/// `Io`); the set stays with no seal and the work files go.
pub async fn write_set(target: &dyn Target, source: SetSource<'_>, cancel: &Arc<AtomicBool>) -> Result<SetReport, BackupError> {
    let mut work = WorkFiles::default();
    make_set(target, source, cancel, &mut work).await
}

async fn make_set(
    target: &dyn Target,
    source: SetSource<'_>,
    cancel: &Arc<AtomicBool>,
    work: &mut WorkFiles,
) -> Result<SetReport, BackupError> {
    check_stop(cancel)?;
    // Before the hold, the copy and any request. The manifest names the key of the target, so it is right by
    // construction; a caller that gives another check value has the wrong key.
    let target_check = if target.encrypted() { target.key_check() } else { None };
    if target.encrypted() && target_check.is_none() {
        return Err(BackupError::NoKey);
    }
    if source.key_check.as_ref().is_some_and(|given| target_check.as_ref().is_some_and(|own| given != own)) {
        return Err(BackupError::WrongKey);
    }
    let set = SetId::new(source.at_ms, source.kind)?;
    // Before the copy and the first file of the set: a target of another deployment is refused as it is.
    claim_owner(target, source.owner).await?;
    // The hold comes before the copy, so no blob that the copy names is swept until the last blob is in the pool.
    let hold = match source.files {
        Some(files) => Some(files.hold_sweeps().await),
        None => None,
    };
    let SetSource { database, files, parts, kind, at_ms, binary, schema_version, key_check: _, owner } = source;
    let work_dir = target.work_dir();
    let work_name = |what: &str| work_dir.join(format!("{}.{what}", set.as_str()));

    let db_path = work.track(work_name("db.sqlite"));
    let copy = {
        let (dest, flag) = (db_path.clone(), cancel.clone());
        let copying = ferrobase_spawn::spawn_blocking(move || {
            let copy = copy_database(&database, &dest, &flag, &SystemPacer, None);
            drop(database);
            copy
        });
        join_error(copying.await)?
    };

    // The database goes first: from here a set that stops stays on the target with no seal (a crash leftover that the
    // prune deletes), and it is never counted.
    target.put_set_file(&set, "db.sqlite", &db_path, &FileSum { sha256: copy.sha256.clone(), bytes: copy.bytes }).await?;

    let blobs_path = work.track(work_name("blobs.txt"));
    let list = if files.is_some() {
        let (from, out) = (db_path.clone(), blobs_path.clone());
        join_error(ferrobase_spawn::spawn_blocking(move || list_blobs(&from, &out)).await)?
    } else {
        create_private(&blobs_path)?.sync_all()?;
        BlobList { bytes: 0, sha256: HEXLOWER.encode(&Sha256::digest([])), count: 0 }
    };

    let (mut copied, mut present, mut blob_bytes) = (0_u64, 0_u64, 0_u64);
    if let Some(files) = files {
        let mut lines = tokio::io::BufReader::new(tokio::fs::File::open(&blobs_path).await?).lines();
        while let Some(hash) = lines.next_line().await? {
            check_stop(cancel)?;
            if !is_hash(&hash) {
                return Err(BackupError::BadName);
            }
            if target.pool_has(&hash).await? {
                present += 1;
                continue;
            }
            blob_bytes += copy_blob(files, target, &hash, work, cancel).await?;
            copied += 1;
        }
    }
    drop(hold);

    let mut entries = vec![
        PartEntry { name: "db.sqlite".into(), bytes: copy.bytes, sha256: copy.sha256.clone(), count: None },
        PartEntry { name: "blobs.txt".into(), bytes: list.bytes, sha256: list.sha256, count: Some(list.count) },
    ];
    let mut staged: Vec<(String, PathBuf)> = Vec::new();
    for (name, part) in parts.iter() {
        check_stop(cancel)?;
        let path = work.track(work_name(&format!("part-{name}")));
        let (source, file, owned_name) = (part.clone(), path.clone(), name.to_string());
        let snapshot = ferrobase_spawn::spawn_blocking(move || {
            let mut out = create_private(&file)?;
            source.snapshot(&mut out).map_err(|_| BackupError::PartFailed { name: owned_name })?;
            out.sync_all()?;
            hash_file(&file)
        });
        let (bytes, sha256) = snapshot.await.map_err(|_| BackupError::PartFailed { name: name.to_string() })??;
        let set_name = format!("parts/{name}");
        entries.push(PartEntry { name: set_name.clone(), bytes, sha256, count: None });
        staged.push((set_name, path));
    }

    work.remove(&db_path);
    staged.insert(0, ("blobs.txt".to_string(), blobs_path));
    for (name, path) in &staged {
        let entry = entries.iter().find(|entry| entry.name == *name).ok_or(BackupError::BadManifest)?;
        target.put_set_file(&set, name, path, &FileSum { sha256: entry.sha256.clone(), bytes: entry.bytes }).await?;
        work.remove(path);
    }

    let encrypted = target.encrypted();
    let manifest = Manifest {
        id: set.clone(),
        kind,
        at: at_ms,
        binary: binary.to_string(),
        schema_version: schema_version.map(str::to_string),
        database_id: copy.database_id,
        owner: owner.to_string(),
        encrypted,
        key_check: target_check,
        parts: entries,
        blob_bytes,
    };
    let manifest_bytes = checked_manifest_bytes(&manifest)?;
    let manifest_path = work.track(work_name("manifest.json"));
    let mut file = create_private(&manifest_path)?;
    file.write_all(&manifest_bytes)?;
    file.sync_all()?;
    let manifest_sum = FileSum { sha256: HEXLOWER.encode(&Sha256::digest(&manifest_bytes)), bytes: manifest_bytes.len() as u64 };
    target.put_set_file(&set, "manifest.json", &manifest_path, &manifest_sum).await?;
    work.remove(&manifest_path);

    // The seal is the hash of the STORED bytes: on an encrypted target they are not the plain bytes.
    let stored = target.get_manifest_stored(&set).await?;
    // The owner is checked again just before the seal: a target that another deployment took meanwhile gets no seal.
    claim_owner(target, &manifest.owner).await?;
    target.put_seal(&set, &seal_text(&stored)).await?;

    let bytes = manifest.parts.iter().map(|part| part.bytes).sum::<u64>() + manifest_bytes.len() as u64;
    tracing::info!(event = "backup_set_done", kind = kind.as_str(), blobs = list.count, copied, present, bytes, "backup_set_done");
    Ok(SetReport { set, bytes, blobs: list.count, blobs_copied: copied, blobs_present: present })
}

/// Reads the blob `hash` from the files store into a work file, checks its SHA-256, and puts it in the pool. Gives its size.
/// The stop flag is read between the chunks of the read and of the store, so a stop waits for one chunk, not one blob.
async fn copy_blob(
    files: &Files,
    target: &dyn Target,
    hash: &str,
    work: &mut WorkFiles,
    cancel: &Arc<AtomicBool>,
) -> Result<u64, BackupError> {
    let missing = || BackupError::BlobMissing { hash12: hash12(hash) };
    let store_error =
        |error: std::io::Error| if error.kind() == ErrorKind::NotFound { missing() } else { BackupError::Store(error.kind()) };
    let mut stream = files.store().open(hash, None).await.map_err(store_error)?;
    let path = work.track(target.work_dir().join(format!("blob-{hash}")));
    let mut file = tokio::fs::File::from_std(create_private(&path)?);
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = stream.next_chunk().await.map_err(store_error)? {
        check_stop(cancel)?;
        hasher.update(&chunk);
        size += chunk.len() as u64;
        file.write_all(&chunk).await?;
    }
    if HEXLOWER.encode(&hasher.finalize()) != hash {
        return Err(BackupError::BlobCorrupt { hash12: hash12(hash) });
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    target.pool_put(hash, &path, cancel).await?;
    work.remove(&path);
    Ok(size)
}
