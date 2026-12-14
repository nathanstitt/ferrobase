//! The prune (ruling 15 of the plan, and the rules of the review of this task).
//!
//! A prune keeps the newest `keep` sealed sets of this deployment (the sets whose manifest names its database id),
//! deletes the older ones, deletes the leftovers of sets that were cut, and then deletes each pool object that no kept set
//! of any deployment names. The rules that keep data safe:
//!
//! - A set of another deployment is never deleted and does not count for `keep`, but its blobs are kept: a pool object is
//!   deleted only when NO sealed set on the target names it.
//! - A sealed set whose manifest or `blobs.txt` cannot be read (a wrong key, a changed byte, a list that is not sorted) is
//!   a set that may name every pool object: the pool part does not run, and one `warn` line says so.
//! - A set with no seal is never counted as kept. It is deleted only when it is older than [`UNSEALED_MIN_AGE_MS`] and is
//!   not another deployment's. A set with no seal that stays (the set of this run, a young set, a foreign one) may be in
//!   progress in another process, whose blobs are in the pool and whose seal is not: the pool part does not run.
//! - The sets are listed again before each page of the pool walk. A set that appeared or changed (a writer started, a
//!   seal was written) stops the pool part: its list was not read.
//! - Order: the sets go first and the kept list is final before the first pool delete, so a crash never leaves a kept set
//!   that names a deleted blob.
//!
//! Names, not hashes: on an encrypted target the pool name is a MAC of the hash that nobody can turn back, so each kept
//! hash is mapped to its pool name and the pool is compared by names. Memory is bounded: a list is read line by line,
//! the names go to sorted runs of at most [`RUN_NAMES`] names, the runs are merged with at most [`MERGE_FAN_IN`] files
//! open, and the walk holds one page of the pool (at most 1 000 names) and one line of the merged file. Disk is bounded by
//! twice the kept lists (65 bytes a blob). Each request has the deadline of its target.

use crate::manifest::{MANIFEST_MAX_BYTES, Manifest, SetId, is_lower_hex, seal_text};
use crate::sealed::SealReader;
use crate::target::{PoolNamer, Target, create_private, open_plain};
use crate::{BackupError, BackupKey};
use data_encoding::HEXLOWER;
use std::fs::{DirBuilder, File};
use std::io::{BufRead as _, BufReader, BufWriter, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, Waker};

/// How old a set with no seal must be before a prune deletes it, in ms: a set that is being written must not be taken for
/// a leftover. A set of another process on a shared S3 target is not seen by any lock, so this age is its protection.
pub const UNSEALED_MIN_AGE_MS: i64 = 24 * 60 * 60 * 1000;
/// The most names that one sorted run holds in memory.
const RUN_NAMES: usize = 65_536;
/// The most files that one merge holds open.
const MERGE_FAN_IN: usize = 64;
/// The most bytes of a `blobs.txt` that a prune reads (a list of 130 million blobs).
const LIST_MAX_BYTES: u64 = 8 << 30;
/// The bytes of a line of a list: 64 hex characters and the newline.
const LINE_BYTES: u64 = 65;

/// What a prune did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// The sealed sets of this deployment that were deleted.
    pub sets_deleted: u64,
    /// The sets with no seal that were deleted.
    pub unsealed_deleted: u64,
    /// The pool objects that were deleted.
    pub blobs_deleted: u64,
    /// Whether the pool part was skipped (a kept list could not be read, or a writer may be active).
    pub pool_skipped: bool,
}

/// How a step of the work runs: on the blocking pool of the runtime, or in place (the blocking form of the local target,
/// which has no runtime).
#[derive(Clone, Copy)]
enum Mode {
    Spawn,
    Inline,
}

async fn run<T: Send + 'static>(mode: Mode, work: impl FnOnce() -> Result<T, BackupError> + Send + 'static) -> Result<T, BackupError> {
    match mode {
        Mode::Inline => work(),
        Mode::Spawn => tokio::task::spawn_blocking(work).await.map_err(|_| BackupError::Io(ErrorKind::Other))?,
    }
}

/// Why the pool part stopped: a list or a set that does not check (a skip, with a code), or a target that failed.
enum Stop {
    Skip(&'static str),
    Fail(BackupError),
}

impl From<BackupError> for Stop {
    // A fault of what the prune reads gives a skip; a target that fails on a delete is `Stop::Fail` by name.
    fn from(error: BackupError) -> Stop {
        Stop::Skip(error.code())
    }
}

/// The prune of ruling 15. `keep` is the number of sealed sets of this deployment to keep (0 is 1); `current` is the set of
/// this run (never deleted, also with no seal); `database_id` is the id of this deployment, and only the sets whose manifest
/// names it are deleted or counted; `now_ms` is the time of the clock of the database, for the age of a set with no seal.
///
/// # Errors
/// A target failure while it lists or deletes; a failure to read a kept set gives `pool_skipped: true`, not an error.
pub async fn prune(
    target: &dyn Target,
    keep: usize,
    current: Option<&SetId>,
    key: Option<&BackupKey>,
    database_id: &str,
    now_ms: i64,
) -> Result<PruneReport, BackupError> {
    prune_core(Mode::Spawn, target, keep, current, key, database_id, now_ms).await
}

/// The blocking form: the same code, driven in place. The target must give futures that are ready at once (the local
/// target's own blocking view).
pub(crate) fn prune_ready(
    target: &dyn Target,
    keep: usize,
    current: Option<&SetId>,
    database_id: &str,
    now_ms: i64,
) -> Result<PruneReport, BackupError> {
    let mut future = std::pin::pin!(prune_core(Mode::Inline, target, keep, current, None, database_id, now_ms));
    match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(done) => done,
        // Not reachable with a ready view; a future that waits is a fault, not a hang.
        Poll::Pending => Err(BackupError::Io(ErrorKind::Other)),
    }
}

/// A sealed set that checks: its manifest (the stored bytes against the seal, then parsed; decrypted with `key` on an
/// encrypted target).
///
/// # Errors
/// `NotSealed` (no seal), `Tampered` (the stored bytes are not the sealed bytes, or do not open), `NoKey`, `WrongKey`,
/// `BadManifest` (a manifest that has a fault, names another set, or is not of the kind of the target), and the faults of
/// the target.
pub async fn read_sealed_manifest(target: &dyn Target, set: &SetId, key: Option<&BackupKey>) -> Result<Manifest, BackupError> {
    let Some(seal) = target.get_seal(set).await? else { return Err(BackupError::NotSealed) };
    let stored = target.get_manifest_stored(set).await?;
    if seal_text(&stored) != seal {
        return Err(BackupError::Tampered);
    }
    parse_stored(target, set, key, &stored)
}

fn parse_stored(target: &dyn Target, set: &SetId, key: Option<&BackupKey>, stored: &[u8]) -> Result<Manifest, BackupError> {
    let plain = if target.encrypted() {
        let key = key.ok_or(BackupError::NoKey)?;
        open_small(key, &format!("{}/manifest.json", set.as_str()), stored)?
    } else {
        stored.to_vec()
    };
    let manifest = Manifest::parse(&plain)?;
    if manifest.id != *set || manifest.encrypted != target.encrypted() {
        return Err(BackupError::BadManifest);
    }
    Ok(manifest)
}

/// The plain bytes of a small sealed object held in memory (the manifest: at most 64 KiB).
fn open_small(key: &BackupKey, name: &str, stored: &[u8]) -> Result<Vec<u8>, BackupError> {
    let mut reader = SealReader::new(key, name, std::io::Cursor::new(stored))?;
    let mut plain = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        if plain.len() + chunk.len() > MANIFEST_MAX_BYTES {
            return Err(BackupError::TooLarge);
        }
        plain.extend_from_slice(&chunk);
    }
    Ok(plain)
}

/// Whether a set with no seal is a leftover of this deployment. No manifest yet (a crash before it) is this deployment's
/// leftover; a manifest that names another deployment, does not open or does not parse is not taken for ours, and the set
/// stays.
async fn unsealed_is_ours(target: &dyn Target, set: &SetId, key: Option<&BackupKey>, database_id: &str) -> bool {
    match target.get_manifest_stored(set).await {
        Err(BackupError::Io(ErrorKind::NotFound)) => true,
        Err(_) => false,
        Ok(stored) => parse_stored(target, set, key, &stored).is_ok_and(|manifest| manifest.database_id == database_id),
    }
}

fn skipped(report: &mut PruneReport, code: &'static str) {
    report.pool_skipped = true;
    // A fixed text with a fixed code: no set id and no name of a blob.
    tracing::warn!(event = "backup_prune_skipped", code, "backup_prune_skipped: the pool was not pruned");
}

async fn prune_core(
    mode: Mode,
    target: &dyn Target,
    keep: usize,
    current: Option<&SetId>,
    key: Option<&BackupKey>,
    database_id: &str,
    now_ms: i64,
) -> Result<PruneReport, BackupError> {
    let keep = keep.max(1);
    let mut report = PruneReport::default();
    let mut remaining = target.sets().await?;

    let mut readable: Vec<(SetId, Manifest)> = Vec::new();
    let mut unreadable: Option<&'static str> = None;
    let mut unsealed: Vec<SetId> = Vec::new();
    for (id, sealed) in &remaining {
        if !sealed {
            unsealed.push(id.clone());
            continue;
        }
        match read_sealed_manifest(target, id, key).await {
            Ok(manifest) => readable.push((id.clone(), manifest)),
            // A set that does not read is not ours to delete and is not counted: its owner is not known.
            Err(error) => {
                unreadable.get_or_insert(error.code());
            }
        }
    }

    let own: Vec<SetId> = readable.iter().filter(|(_, manifest)| manifest.database_id == database_id).map(|(id, _)| id.clone()).collect();
    let old = own.len().saturating_sub(keep);
    for id in own.iter().take(old).filter(|id| current != Some(*id)) {
        target.delete_set(id).await?;
        report.sets_deleted += 1;
        remaining.retain(|(other, _)| other != id);
        readable.retain(|(other, _)| other != id);
    }

    // A set with no seal that stays may be a writer in progress.
    let mut writer_may_be_active = false;
    for id in &unsealed {
        let leftover =
            current != Some(id) && id.is_older_than(now_ms, UNSEALED_MIN_AGE_MS) && unsealed_is_ours(target, id, key, database_id).await;
        if leftover {
            target.delete_set(id).await?;
            report.unsealed_deleted += 1;
            remaining.retain(|(other, _)| other != id);
        } else {
            writer_may_be_active = true;
        }
    }

    if let Some(code) = unreadable {
        skipped(&mut report, code);
    } else if writer_may_be_active {
        skipped(&mut report, "set_in_progress");
    } else if readable.is_empty() {
        // With no kept set, "no kept set names it" is true of each pool object: that proves nothing.
        skipped(&mut report, "no_kept_set");
    } else {
        match prune_pool(mode, target, &readable, &remaining, &mut report).await {
            Ok(()) => {}
            Err(Stop::Skip(code)) => skipped(&mut report, code),
            Err(Stop::Fail(error)) => return Err(error),
        }
    }
    Ok(report)
}

/// A private work directory below the work directory of the target, removed when it drops.
struct PruneDir(PathBuf);

impl PruneDir {
    fn new(base: &Path) -> Result<PruneDir, BackupError> {
        let mut random = [0_u8; 8];
        getrandom::fill(&mut random).map_err(|_| BackupError::Random)?;
        let path = base.join(format!("prune-{}", HEXLOWER.encode(&random)));
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(PruneDir(path))
    }
}

impl Drop for PruneDir {
    fn drop(&mut self) {
        // A leftover is removed when the target opens again.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn prune_pool(
    mode: Mode,
    target: &dyn Target,
    kept: &[(SetId, Manifest)],
    expected_sets: &[(SetId, bool)],
    report: &mut PruneReport,
) -> Result<(), Stop> {
    let dir = PruneDir::new(target.work_dir())?;
    let namer = target.pool_namer();
    let mut runs: Vec<PathBuf> = Vec::new();
    for (index, (id, manifest)) in kept.iter().enumerate() {
        let entry = manifest.part("blobs.txt").ok_or(BackupError::BadManifest)?;
        let count = entry.count.ok_or(BackupError::BadManifest)?;
        if entry.bytes > LIST_MAX_BYTES {
            return Err(Stop::Skip("too_large"));
        }
        let list = dir.0.join(format!("list-{index}"));
        let (hash, length) = target.get_set_file(id, "blobs.txt", &list, entry.bytes).await?;
        // The list is checked against the sealed manifest before one line of it is trusted.
        if hash != entry.sha256 || length != entry.bytes {
            return Err(Stop::Skip("tampered"));
        }
        let (namer, work) = (namer.clone(), dir.0.clone());
        runs.extend(run(mode, move || name_runs(&list, count, &namer, &work, index)).await?);
    }
    let work = dir.0.clone();
    let union = run(mode, move || merge_runs(runs, &work)).await?;
    let mut union = Some(run(mode, move || Union::open(&union)).await?);

    let mut after: Option<String> = None;
    loop {
        // A set that appeared or changed since the lists were read is not covered by them.
        if target.sets().await.map_err(Stop::Fail)? != expected_sets {
            return Err(Stop::Skip("sets_changed"));
        }
        let page = target.pool_page(after.as_deref()).await.map_err(Stop::Fail)?;
        let Some(last) = page.last().cloned() else { return Ok(()) };
        let in_order = page.windows(2).all(|pair| pair[0] < pair[1]) && after.as_ref().is_none_or(|before| page[0] > *before);
        if !in_order || !page.iter().all(|name| is_lower_hex(name, 64)) {
            return Err(Stop::Fail(BackupError::BadName));
        }
        let Some(mut walking) = union.take() else { return Ok(()) };
        let (back, doomed) = run(mode, move || {
            let doomed = walking.unnamed(&page)?;
            Ok((walking, doomed))
        })
        .await?;
        union = Some(back);
        for name in &doomed {
            target.pool_delete(name).await.map_err(Stop::Fail)?;
            report.blobs_deleted += 1;
        }
        after = Some(last);
    }
}

/// Reads the next line of a list: 64 lower-case hex characters and a newline, at most 65 bytes read. `false` at the end.
fn read_hash_line(reader: &mut impl std::io::BufRead, bytes: &mut Vec<u8>, line: &mut String) -> Result<bool, BackupError> {
    bytes.clear();
    let read = reader.by_ref().take(LINE_BYTES).read_until(b'\n', bytes)?;
    if read == 0 {
        return Ok(false);
    }
    let text = match bytes.as_slice() {
        [text @ .., b'\n'] if text.len() == 64 => std::str::from_utf8(text).map_err(|_| BackupError::BadManifest)?,
        _ => return Err(BackupError::BadManifest),
    };
    if !is_lower_hex(text, 64) {
        return Err(BackupError::BadManifest);
    }
    line.clear();
    line.push_str(text);
    Ok(true)
}

/// Reads one kept list (hashes, strictly increasing, `count` lines) and writes its pool names as sorted runs of at most
/// [`RUN_NAMES`]. Gives the run files. The list file goes.
fn name_runs(list: &Path, count: u64, namer: &PoolNamer, dir: &Path, index: usize) -> Result<Vec<PathBuf>, BackupError> {
    let mut reader = BufReader::new(open_plain(list)?);
    let (mut bytes, mut line, mut previous) = (Vec::with_capacity(66), String::new(), String::new());
    let (mut names, mut runs) = (Vec::new(), Vec::new());
    let mut seen = 0_u64;
    while read_hash_line(&mut reader, &mut bytes, &mut line)? {
        // The writer sorts and never repeats a hash; a list that does not is not the list of a set.
        if seen > 0 && line.as_str() <= previous.as_str() {
            return Err(BackupError::BadManifest);
        }
        previous.clone_from(&line);
        seen += 1;
        if seen > count {
            return Err(BackupError::BadManifest);
        }
        names.push(namer(&line)?);
        if names.len() == RUN_NAMES {
            runs.push(write_run(dir, &format!("run-{index}-{}", runs.len()), &mut names)?);
        }
    }
    if seen != count {
        return Err(BackupError::BadManifest);
    }
    if !names.is_empty() {
        runs.push(write_run(dir, &format!("run-{index}-{}", runs.len()), &mut names)?);
    }
    drop(reader);
    std::fs::remove_file(list)?;
    Ok(runs)
}

/// Sorts the names, drops the repeats, and writes them one a line. Empties `names`.
fn write_run(dir: &Path, name: &str, names: &mut Vec<String>) -> Result<PathBuf, BackupError> {
    names.sort_unstable();
    names.dedup();
    let path = dir.join(name);
    let mut out = BufWriter::new(create_private(&path)?);
    for entry in names.iter() {
        out.write_all(entry.as_bytes())?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    names.clear();
    Ok(path)
}

/// One sorted file of names that a merge reads, with its first line.
struct Head {
    reader: BufReader<File>,
    text: String,
    live: bool,
    bytes: Vec<u8>,
}

impl Head {
    fn open(path: &Path) -> Result<Head, BackupError> {
        let mut head = Head { reader: BufReader::new(open_plain(path)?), text: String::new(), live: false, bytes: Vec::with_capacity(66) };
        head.advance()?;
        Ok(head)
    }

    fn advance(&mut self) -> Result<(), BackupError> {
        self.live = read_hash_line(&mut self.reader, &mut self.bytes, &mut self.text)?;
        Ok(())
    }
}

/// Merges sorted files of names into the one file `out` with no repeat. At most [`MERGE_FAN_IN`] files are open.
fn merge_group(inputs: &[PathBuf], out: &Path) -> Result<(), BackupError> {
    let mut heads = inputs.iter().map(|path| Head::open(path)).collect::<Result<Vec<_>, _>>()?;
    let mut writer = BufWriter::new(create_private(out)?);
    let mut last = String::new();
    let mut wrote = false;
    while let Some(smallest) = heads.iter().filter(|head| head.live).map(|head| head.text.as_str()).min().map(str::to_string) {
        if !wrote || smallest != last {
            writer.write_all(smallest.as_bytes())?;
            writer.write_all(b"\n")?;
            last.clone_from(&smallest);
            wrote = true;
        }
        for head in heads.iter_mut().filter(|head| head.live && head.text == smallest) {
            head.advance()?;
        }
    }
    writer.flush()?;
    Ok(())
}

/// Merges the runs in passes of [`MERGE_FAN_IN`] files into one file of sorted names. Gives its path.
fn merge_runs(mut runs: Vec<PathBuf>, dir: &Path) -> Result<PathBuf, BackupError> {
    let mut pass = 0_usize;
    while runs.len() > 1 {
        let mut next = Vec::new();
        for (group_index, group) in runs.chunks(MERGE_FAN_IN).enumerate() {
            let [single] = group else {
                let out = dir.join(format!("merge-{pass}-{group_index}"));
                merge_group(group, &out)?;
                for input in group {
                    std::fs::remove_file(input)?;
                }
                next.push(out);
                continue;
            };
            next.push(single.clone());
        }
        runs = next;
        pass += 1;
    }
    match runs.pop() {
        Some(only) => Ok(only),
        // No kept set names a blob: the union is empty.
        None => {
            let path = dir.join("union-empty");
            create_private(&path)?.sync_all()?;
            Ok(path)
        }
    }
}

/// The merged names of all kept sets, read one line at a time.
struct Union(Head);

impl Union {
    fn open(path: &Path) -> Result<Union, BackupError> {
        Head::open(path).map(Union)
    }

    /// The names of `page` (in order, after the names of the last call) that no kept set names.
    fn unnamed(&mut self, page: &[String]) -> Result<Vec<String>, BackupError> {
        let mut doomed = Vec::new();
        for name in page {
            while self.0.live && self.0.text.as_str() < name.as_str() {
                self.0.advance()?;
            }
            if !(self.0.live && self.0.text == *name) {
                doomed.push(name.clone());
            }
        }
        Ok(doomed)
    }
}
