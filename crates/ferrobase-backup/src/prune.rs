//! The prune (ruling 15 of the plan, and the rulings of the review of this task).
//!
//! A target belongs to ONE deployment ([`claim_owner`]): every write of a set and every prune records or checks the owner
//! (the backup owner id of the database, which a new database id does not change) first, and another owner is refused. Within one deployment the caller runs the set writers and the prune one at a
//! time (the lock of the data directory, the set-writer mutex of the process, the lock of a local target), so while a prune
//! runs no writer runs, and a set with no seal is a leftover of a set that was cut.
//!
//! A prune keeps the newest `keep` sealed sets, deletes the older ones and the leftovers, and then deletes each pool object
//! that no kept set names. The rules that keep data safe:
//!
//! - A sealed set whose manifest or `blobs.txt` cannot be read (a wrong key, a changed byte, a list that is not sorted) is
//!   a set that may name every pool object: the pool part does not run, and one `warn` line says so.
//! - A set with no seal is never counted as kept. Under the lock it is dead and is deleted, unless its manifest names
//!   another owner (a defense: it cannot happen by design), or it is the set of this run.
//! - The sets are listed again before each page of the pool walk, as a defense: a set that appeared or changed stops the
//!   pool part.
//! - Order: the sets go first and the kept list is final before the first pool delete, so a crash never leaves a kept set
//!   that names a deleted blob.
//!
//! Names, not hashes: on an encrypted target the pool name is a MAC of the hash that nobody can turn back, so each kept
//! hash is mapped to its pool name and the pool is compared by names. Memory is bounded: a set is held as its id, its
//! owner and the entry of its `blobs.txt`; a list is read line by line, the names go to sorted runs of at most
//! `RUN_NAMES` names, the runs are merged with at most `MERGE_FAN_IN` files open (a heap of byte arrays, no text for a
//! line), and the walk holds one page of the pool (at most 1 000 names) and one line of the merged file. Disk is bounded by
//! twice the kept lists (65 bytes a blob). Each request has the deadline of its target.

use crate::manifest::{MANIFEST_MAX_BYTES, Manifest, SetId, is_lower_hex, seal_text};
use crate::sealed::open_bytes;
use crate::target::{PoolNamer, Target, claim_owner, create_private, open_plain};
use crate::{BackupError, BackupKey};
use data_encoding::HEXLOWER;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::{DirBuilder, File};
use std::io::{BufRead, BufReader, BufWriter, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, Waker};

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
    /// Whether the pool part did not run to its end (a kept list could not be read, or a set appeared). Some pool objects
    /// can be deleted already when a later page stops it.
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
        Mode::Spawn => ferrobase_spawn::spawn_blocking(work).await.map_err(|_| BackupError::Io(ErrorKind::Other))?,
    }
}

/// Why the pool part stopped: a list or a set that does not check (a skip, with a code), or a fault that is an error.
enum Stop {
    Skip(&'static str),
    Fail(BackupError),
}

impl From<BackupError> for Stop {
    // What the prune reads from the target and does not check gives a skip.
    fn from(error: BackupError) -> Stop {
        Stop::Skip(error.code())
    }
}

/// A fault of the local work directory (a full or broken disk) is an error; a fault of a list is a skip.
fn work_stop(error: BackupError) -> Stop {
    match error {
        BackupError::Io(_) | BackupError::Random => Stop::Fail(error),
        other => Stop::Skip(other.code()),
    }
}

/// The prune of ruling 15. `keep` is the number of sealed sets of this deployment to keep (0 is 1); `current` is the set
/// of this run (never deleted, also with no seal); `owner` is the backup owner id of this deployment.
///
/// The caller MUST hold the writer lock of the target for the whole call (the same lock that a set writer holds for its
/// whole write): the prune treats a set with no seal as dead. Tasks that write and prune run one after the other under it.
///
/// # Errors
/// `OtherOwner` or another fault when the target belongs to another deployment or its owner cannot be read (nothing changes);
/// a target failure while it lists or deletes; a local work directory that fails. A failure to read a kept set gives
/// `pool_skipped: true`, not an error.
pub async fn prune(
    target: &dyn Target,
    keep: usize,
    current: Option<&SetId>,
    key: Option<&BackupKey>,
    owner: &str,
) -> Result<PruneReport, BackupError> {
    prune_core(Mode::Spawn, target, keep, current, key, owner).await
}

/// The blocking form: the same code, driven in place. The target must give futures that are ready at once (the local
/// target's own blocking view).
pub(crate) fn prune_ready(target: &dyn Target, keep: usize, current: Option<&SetId>, owner: &str) -> Result<PruneReport, BackupError> {
    poll_ready(prune_core(Mode::Inline, target, keep, current, None, owner))
}

/// Drives a future that is ready at once (the work of the blocking view of the local target) without a runtime.
pub(crate) fn poll_ready<T>(future: impl std::future::Future<Output = Result<T, BackupError>>) -> Result<T, BackupError> {
    let mut future = std::pin::pin!(future);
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
        open_bytes(key, &format!("{}/manifest.json", set.as_str()), stored, MANIFEST_MAX_BYTES)?
    } else {
        stored.to_vec()
    };
    let manifest = Manifest::parse(&plain)?;
    if manifest.id != *set || manifest.encrypted != target.encrypted() {
        return Err(BackupError::BadManifest);
    }
    Ok(manifest)
}

/// Whether a set with no seal is a leftover of this deployment. No manifest yet (a crash before it) is one; a manifest
/// that names another owner, does not open or does not parse is not taken for ours, and the set stays (a defense: the
/// owner of the target makes this impossible by design).
async fn unsealed_is_ours(target: &dyn Target, set: &SetId, key: Option<&BackupKey>, owner: &str) -> bool {
    match target.get_manifest_stored(set).await {
        Err(BackupError::Io(ErrorKind::NotFound)) => true,
        Err(_) => false,
        Ok(stored) => parse_stored(target, set, key, &stored).is_ok_and(|manifest| manifest.owner == owner),
    }
}

fn skipped(report: &mut PruneReport, code: &'static str) {
    let started = report.blobs_deleted > 0;
    report.pool_skipped = true;
    // Fixed texts with a fixed code: no set id and no name of a blob.
    if started {
        tracing::warn!(event = "backup_prune_skipped", code, "backup_prune_skipped: the pool prune stopped before its end");
    } else {
        tracing::warn!(event = "backup_prune_skipped", code, "backup_prune_skipped: the pool was not pruned");
    }
}

/// What the pool part keeps of a kept set: its id and the entry of its `blobs.txt` (not the manifest).
struct Kept {
    id: SetId,
    /// The `at` of the manifest: the age of the set.
    at: i64,
    owner: String,
    list_bytes: u64,
    list_sha256: String,
    list_count: u64,
}

impl Kept {
    fn of(id: &SetId, manifest: &Manifest) -> Option<Kept> {
        let entry = manifest.part("blobs.txt")?;
        Some(Kept {
            id: id.clone(),
            at: manifest.at,
            owner: manifest.owner.clone(),
            list_bytes: entry.bytes,
            list_sha256: entry.sha256.clone(),
            list_count: entry.count?,
        })
    }
}

async fn prune_core(
    mode: Mode,
    target: &dyn Target,
    keep: usize,
    current: Option<&SetId>,
    key: Option<&BackupKey>,
    owner: &str,
) -> Result<PruneReport, BackupError> {
    // Before anything is read or changed: a target of another deployment is refused as it is.
    claim_owner(target, owner).await?;
    let keep = keep.max(1);
    let mut report = PruneReport::default();
    let mut remaining = target.sets().await?;

    let mut readable: Vec<Kept> = Vec::new();
    let mut unreadable: Option<&'static str> = None;
    let mut unsealed: Vec<SetId> = Vec::new();
    for (id, sealed) in &remaining {
        if !sealed {
            unsealed.push(id.clone());
            continue;
        }
        match read_sealed_manifest(target, id, key).await {
            Ok(manifest) => match Kept::of(id, &manifest) {
                Some(kept) => readable.push(kept),
                None => {
                    unreadable.get_or_insert(BackupError::BadManifest.code());
                }
            },
            // A set that does not read is not counted and not deleted: it is not known to be ours.
            Err(error) => {
                unreadable.get_or_insert(error.code());
            }
        }
    }

    // Oldest first by the time of the manifest: an id holds whole seconds and a random part, so its order is not the order
    // of the sets. The set of this run is last, also after a clock that went back: it is one of the `keep` sets.
    let mut own: Vec<(bool, i64, SetId)> =
        readable.iter().filter(|kept| kept.owner == owner).map(|kept| (current == Some(&kept.id), kept.at, kept.id.clone())).collect();
    own.sort();
    let old = own.len().saturating_sub(keep);
    for (_, _, id) in own.iter().take(old) {
        target.delete_set(id).await?;
        report.sets_deleted += 1;
        remaining.retain(|(other, _)| other != id);
        readable.retain(|kept| kept.id != *id);
    }

    // A set with no seal that stays (the set of this run, or a set that names another owner) may be a writer.
    let mut unsealed_stays = false;
    for id in &unsealed {
        if current != Some(id) && unsealed_is_ours(target, id, key, owner).await {
            target.delete_set(id).await?;
            report.unsealed_deleted += 1;
            remaining.retain(|(other, _)| other != id);
        } else {
            unsealed_stays = true;
        }
    }

    if let Some(code) = unreadable {
        skipped(&mut report, code);
    } else if unsealed_stays {
        skipped(&mut report, "set_in_progress");
    } else if readable.is_empty() {
        // With no kept set, "no kept set names it" is true of each pool object: that proves nothing.
        skipped(&mut report, "no_kept_set");
    } else {
        // Checked again before the pool part: a target that another deployment took meanwhile loses no pool object.
        claim_owner(target, owner).await?;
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
    kept: &[Kept],
    expected_sets: &[(SetId, bool)],
    report: &mut PruneReport,
) -> Result<(), Stop> {
    let dir = PruneDir::new(target.work_dir()).map_err(work_stop)?;
    let namer = target.pool_namer();
    let mut runs: Vec<PathBuf> = Vec::new();
    for (index, set) in kept.iter().enumerate() {
        if set.list_bytes > LIST_MAX_BYTES {
            return Err(Stop::Skip("too_large"));
        }
        let list = dir.0.join(format!("list-{index}"));
        let (hash, length) = target.get_set_file(&set.id, "blobs.txt", &list, set.list_bytes).await?;
        // The list is checked against the sealed manifest before one line of it is trusted.
        if hash != set.list_sha256 || length != set.list_bytes {
            return Err(Stop::Skip("tampered"));
        }
        let (namer, work, count) = (namer.clone(), dir.0.clone(), set.list_count);
        runs.extend(run(mode, move || name_runs(&list, count, &namer, &work, index)).await.map_err(work_stop)?);
    }
    let work = dir.0.clone();
    let union = run(mode, move || merge_runs(runs, &work)).await.map_err(work_stop)?;
    let mut union = Some(run(mode, move || Union::open(&union)).await.map_err(work_stop)?);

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
        .await
        .map_err(work_stop)?;
        union = Some(back);
        for name in &doomed {
            target.pool_delete(name).await.map_err(Stop::Fail)?;
            report.blobs_deleted += 1;
        }
        after = Some(last);
    }
}

/// Reads the next line of a list: 64 lower-case hex characters and a newline, at most 65 bytes read. `None` at the end.
fn read_hash_line(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> Result<Option<[u8; 64]>, BackupError> {
    bytes.clear();
    let read = reader.by_ref().take(LINE_BYTES).read_until(b'\n', bytes)?;
    if read == 0 {
        return Ok(None);
    }
    let [text @ .., b'\n'] = bytes.as_slice() else { return Err(BackupError::BadManifest) };
    let line: [u8; 64] = text.try_into().map_err(|_| BackupError::BadManifest)?;
    if !line.iter().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)) {
        return Err(BackupError::BadManifest);
    }
    Ok(Some(line))
}

/// Reads one kept list (hashes, strictly increasing, `count` lines) and writes its pool names as sorted runs of at most
/// [`RUN_NAMES`]. Gives the run files. The list file goes.
fn name_runs(list: &Path, count: u64, namer: &PoolNamer, dir: &Path, index: usize) -> Result<Vec<PathBuf>, BackupError> {
    let mut reader = BufReader::new(open_plain(list)?);
    let mut bytes = Vec::with_capacity(66);
    let (mut names, mut runs) = (Vec::new(), Vec::new());
    let (mut seen, mut previous) = (0_u64, None::<[u8; 64]>);
    while let Some(line) = read_hash_line(&mut reader, &mut bytes)? {
        // The writer sorts and never repeats a hash; a list that does not is not the list of a set.
        if previous.is_some_and(|before| line <= before) {
            return Err(BackupError::BadManifest);
        }
        previous = Some(line);
        seen += 1;
        if seen > count {
            return Err(BackupError::BadManifest);
        }
        names.push(namer(std::str::from_utf8(&line).map_err(|_| BackupError::BadManifest)?)?);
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
    text: [u8; 64],
    live: bool,
    bytes: Vec<u8>,
}

impl Head {
    fn open(path: &Path) -> Result<Head, BackupError> {
        let mut head = Head { reader: BufReader::new(open_plain(path)?), text: [0; 64], live: false, bytes: Vec::with_capacity(66) };
        head.advance()?;
        Ok(head)
    }

    fn advance(&mut self) -> Result<(), BackupError> {
        match read_hash_line(&mut self.reader, &mut self.bytes)? {
            Some(line) => {
                self.text = line;
                self.live = true;
            }
            None => self.live = false,
        }
        Ok(())
    }
}

/// Merges sorted files of names into the one file `out` with no repeat. At most [`MERGE_FAN_IN`] files are open; a heap
/// holds one line of each, and no line is made into a text.
fn merge_group(inputs: &[PathBuf], out: &Path) -> Result<(), BackupError> {
    let mut heads = inputs.iter().map(|path| Head::open(path)).collect::<Result<Vec<_>, _>>()?;
    let mut writer = BufWriter::new(create_private(out)?);
    let mut heap: BinaryHeap<Reverse<([u8; 64], usize)>> =
        heads.iter().enumerate().filter(|(_, head)| head.live).map(|(index, head)| Reverse((head.text, index))).collect();
    let mut last: Option<[u8; 64]> = None;
    while let Some(Reverse((text, index))) = heap.pop() {
        if last != Some(text) {
            writer.write_all(&text)?;
            writer.write_all(b"\n")?;
            last = Some(text);
        }
        let head = heads.get_mut(index).ok_or(BackupError::BadManifest)?;
        head.advance()?;
        if head.live {
            heap.push(Reverse((head.text, index)));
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
            while self.0.live && self.0.text.as_slice() < name.as_bytes() {
                self.0.advance()?;
            }
            if !(self.0.live && self.0.text.as_slice() == name.as_bytes()) {
                doomed.push(name.clone());
            }
        }
        Ok(doomed)
    }
}
