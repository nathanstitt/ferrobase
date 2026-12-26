//! The step of a rollout for one org (plan 9-3, rulings 30 and 31): an open org moves to a shard of the new binary; a
//! closed org gets the pre-open copy and then the new binary. The first open after a pre-open copy checks the new
//! binary: a failed open puts the copy back, gives the org its old binary again and halts the rollout.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use serde_json::json;

use super::{
    BUILD_FAILED_PREFIX, Entry, Inner, Lifecycle, NO_ANSWER, NO_SHARD, OPEN_FAILED, PREBUILT_MISMATCH, SHARD_ENDED, SHARD_REFUSED,
    moves::{
        Dest, RESTORABLE, copy_trees, deploy_dir, entry_names, remove_snapshot_files, remove_unlisted_databases, restore_snapshot,
        restore_trees,
    },
};
use crate::{
    binaries::BinaryHash,
    fsat,
    lifecycle::{MoveError, MoveOutcome},
    store::{OperationRow, OrgRow, RolloutOrgState, RolloutState, StoreError},
};

/// The kind of the operation row of the pre-open copy of a closed org.
pub const UPGRADE_COPY_KIND: &str = "upgrade_copy";

/// The state of a pre-open copy whose org waits for its first open with the new binary: its copy stays.
pub(super) const UPGRADE_COPIED: &str = "copied";

/// The state of a pre-open copy after the first good open: its copy is gone.
const UPGRADE_OPENED: &str = "opened";

/// The state of a pre-open copy after a failed first open: the copy came back, and it stays `SNAPSHOT_KEEP`.
const UPGRADE_REVERTED: &str = "reverted";

/// The state of a pre-open copy that failed or that a stop cut: the org keeps its binary, and the copy is removed.
const UPGRADE_FAILED: &str = "failed";

/// The state of a pre-open copy that a later pre-open copy of the same org replaced: its copy is removed.
const UPGRADE_REPLACED: &str = "replaced";

/// The kind of the org event of a failed first open after a pre-open copy; its detail is the reason of the refusal.
const UPGRADE_REVERTED_EVENT: &str = "upgrade_reverted";

/// What the step of a rollout did for one org.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeStep {
    /// The org was open: the move to the binary ended with this outcome.
    Moved(MoveOutcome),
    /// The org was closed: the pre-open copy was made, and the org has the new binary.
    Copied,
}

/// The note of an ended pre-open copy: what a failed first open puts back.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct CopyNote {
    /// The databases of `db/` in the copy (names of [`RESTORABLE`]).
    files: Vec<String>,
    /// The trees of `data/` in the copy (`upgrade-<id>-<tree>`).
    trees: Vec<String>,
    /// The binary of the org before the copy (`None`: the default binary).
    from: Option<String>,
    /// The rollout of the copy, when a rollout made it.
    rollout: Option<i64>,
    /// The build key and the stamp of the org before the copy: a failed first open puts that build back.
    build: Option<String>,
    /// The stamp of [`CopyNote::build`].
    hash: Option<String>,
}

/// A pre-open copy whose org waits for its first open.
#[derive(Debug, Clone)]
pub(super) struct CopiedUpgrade {
    id: i64,
    note: CopyNote,
}

/// The directory of the pre-open copy `id` of `slug`: `control/deploy/<slug>/upgrade-<id>/`.
#[must_use]
pub fn upgrade_dir(root: &Path, slug: &str, id: i64) -> PathBuf {
    deploy_dir(root, slug).join(format!("upgrade-{id}"))
}

/// True when the refusal `reason` of a first open can come from the new binary (I-2): a shard of it did not start,
/// ended, refused the open or gave no answer, the build with it failed, or the shard refused that build. A back-off,
/// a failed store, a held org, a lost helper, a failed give, an operation with no end or failed org files is no verdict
/// on the binary.
///
/// The ruling of I-3 makes each open a first open, also the open of a package operation of the org. When that open
/// fails because of the package (for example, its migration), the reason is a verdict too (N-2): the org goes back to
/// its old binary and the rollout halts. No data is lost, and the operator resumes the rollout.
pub(super) fn upgrade_failure(reason: &str) -> bool {
    [NO_SHARD, SHARD_ENDED, SHARD_REFUSED, NO_ANSWER, OPEN_FAILED, PREBUILT_MISMATCH].contains(&reason)
        || reason.starts_with(BUILD_FAILED_PREFIX)
}

impl Lifecycle {
    /// The step of the rollout `rollout` for the org `slug` to the binary `to` (`None`: the default binary): an open
    /// org moves to a shard of the key with `to` ([`super::Target::Binary`]); a closed org gets the pre-open copy of its
    /// databases, `files/` and `packages/`, and then `orgs.binary` = `to` (ruling 31). The step runs on its own task
    /// and holds a place of `router.moves.concurrency` and the org lock.
    ///
    /// # Errors
    ///
    /// A [`MoveError`]; [`MoveError::CopyFailed`] when the pre-open copy failed (the org keeps its binary).
    pub async fn upgrade_org(&self, slug: &str, to: Option<BinaryHash>, rollout: Option<i64>) -> Result<UpgradeStep, MoveError> {
        let (inner, slug) = (Arc::clone(&self.inner), slug.to_string());
        let task = ferrobase_spawn::spawn(async move {
            let _place = inner.move_place(&slug).await;
            let entry = inner.entry(&slug);
            let _org = entry.lock.lock().await;
            let to = to.map(String::from);
            if inner.open_now(&entry).is_some() {
                return inner.move_locked(&entry, Dest::Binary(to)).await.map(UpgradeStep::Moved);
            }
            inner.pre_open_copy(&entry, to, rollout).await.map(|()| UpgradeStep::Copied)
        });
        task.await.map_err(|error| MoveError::Stopped(error.to_string()))?
    }

    /// The end of the pre-open copy `operation` of `slug` that a stop cut (checklist 24): its files are removed, and it
    /// ends `failed`; the org keeps its binary. A failure has one `error` line, and the next start tries again.
    pub async fn resolve_upgrade_copy(&self, slug: &str, operation: &OperationRow) {
        let inner = &self.inner;
        let (root, owned, id) = (inner.settings.root.clone(), slug.to_string(), operation.id);
        match ferrobase_spawn::spawn_blocking(move || remove_snapshot_files(&root, &owned, "upgrade", id)).await {
            Ok(Ok(())) => {}
            other => {
                tracing::error!(org = %slug, operation = id, result = ?other, "the files of a pre-open copy that a stop cut were not removed; the next start tries again");
                return;
            }
        }
        let detail = json!({ "error": "the router stopped during the pre-open copy; the org keeps its binary" }).to_string();
        match inner.store.end_operation(id, UPGRADE_FAILED, inner.timer.now_ms(), Some(&detail)).await {
            Ok(()) => tracing::warn!(org = %slug, operation = id, "a pre-open copy that a stop cut ended; the org keeps its binary"),
            Err(error) => {
                tracing::error!(org = %slug, operation = id, error = %error, "the end of a pre-open copy that a stop cut cannot be written; the next start tries again");
            }
        }
    }
}

impl Inner {
    /// The pre-open copy of the closed org of `entry` and its new binary `to` (ruling 31); the caller holds the org
    /// lock. The row `upgrade_copy` comes first; the copy goes to `control/deploy/<slug>/upgrade-<id>/` (mode 0700);
    /// the end `copied` and `orgs.binary` = `to` are one transaction.
    async fn pre_open_copy(&self, entry: &Entry, to: Option<String>, rollout: Option<i64>) -> Result<(), MoveError> {
        let slug = entry.slug.as_str();
        if self.halted() {
            return Err(MoveError::Halted);
        }
        let row = match self.store.org_by_slug(slug).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(MoveError::NotOpen),
            Err(error) => return Err(MoveError::Store(error.code().to_string())),
        };
        match self.store.has_open_operation(&row.id).await {
            Ok(false) => {}
            Ok(true) => return Err(MoveError::Busy),
            Err(error) => return Err(MoveError::Store(error.code().to_string())),
        }
        let earlier = self.copied_upgrade(&row).await;
        let id = self
            .store
            .start_operation(&row.id, UPGRADE_COPY_KIND, self.timer.now_ms())
            .await
            .map_err(|error| MoveError::Store(error.code().to_string()))?;
        let (files, trees) = match self.copy_closed_org(slug, id).await {
            Ok(copied) => copied,
            Err(text) => {
                tracing::error!(org = %slug, operation = id, error = %text, "the pre-open copy failed; the org keeps its binary");
                self.remove_upgrade_files(slug, id).await;
                let detail = json!({ "error": text }).to_string();
                if let Err(error) = self.store.end_operation(id, UPGRADE_FAILED, self.timer.now_ms(), Some(&detail)).await {
                    tracing::error!(org = %slug, operation = id, error = %error, "the end of a failed pre-open copy cannot be written; the next start ends it");
                }
                return Err(MoveError::CopyFailed(text));
            }
        };
        let note =
            CopyNote { files, trees, from: row.binary.clone(), rollout, build: row.build_key.clone(), hash: row.inputs_hash.clone() };
        let detail = serde_json::to_string(&note).map_err(|error| MoveError::CopyFailed(format!("the note: {error}")))?;
        self.store
            .end_operation_with_binary(id, UPGRADE_COPIED, self.timer.now_ms(), Some(&detail), to.as_deref())
            .await
            .map_err(|error| MoveError::Store(error.code().to_string()))?;
        tracing::info!(org = %slug, operation = id, "the pre-open copy is made; the next open of the org uses the new binary");
        // The org waits for one first open only: an earlier copy that no open checked goes.
        if let Some(earlier) = earlier {
            match self.store.set_ended_operation_state(earlier.id, UPGRADE_COPIED, UPGRADE_REPLACED).await {
                Ok(true) => self.remove_upgrade_files(slug, earlier.id).await,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(org = %slug, operation = earlier.id, error = %error, "an earlier pre-open copy was not marked replaced");
                }
            }
        }
        Ok(())
    }

    /// Copies the databases, `files/` and `packages/` of the closed org `slug` for the pre-open copy `id`; no shard
    /// holds the org directory then. Gives the names of the copied databases and trees.
    async fn copy_closed_org(&self, slug: &str, id: i64) -> Result<(Vec<String>, Vec<String>), String> {
        self.free_holder(slug).await.map_err(|_| "a shard holds the org and did not close it".to_string())?;
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|error| format!("the give back: {error}"))?;
        }
        let (root, owned, bound) = (self.settings.root.clone(), slug.to_string(), crate::packages::copy_bound(&self.settings));
        ferrobase_spawn::spawn_blocking(move || copy_org_files(&root, &owned, id, bound))
            .await
            .map_err(|error| format!("the copy stopped: {error}"))?
            .map_err(|error| format!("the copy: {error}"))
    }

    /// Removes the files of the pre-open copy `id` of `slug`; a failure has one `warn` line (the sweep tries again).
    async fn remove_upgrade_files(&self, slug: &str, id: i64) {
        let (root, owned) = (self.settings.root.clone(), slug.to_string());
        match ferrobase_spawn::spawn_blocking(move || remove_snapshot_files(&root, &owned, "upgrade", id)).await {
            Ok(Ok(())) => {}
            other => {
                tracing::warn!(org = %slug, operation = id, result = ?other, "the files of a pre-open copy were not removed; the sweep tries again");
            }
        }
    }

    /// The pre-open copy of the org `row` that waits for its first open, or `None`.
    pub(super) async fn copied_upgrade(&self, row: &OrgRow) -> Option<CopiedUpgrade> {
        let last = match self.store.last_operation(&row.id, UPGRADE_COPY_KIND).await {
            Ok(last) => last?,
            Err(error) => {
                tracing::error!(org = %row.slug, error = %error, "the store cannot read the last pre-open copy of an org; no pre-open copy is checked at this open");
                return None;
            }
        };
        if last.state != UPGRADE_COPIED || last.ended_at.is_none() {
            return None;
        }
        if let Some(Ok(note)) = last.detail.as_deref().map(ferrobase_json::from_str::<CopyNote>) {
            return Some(CopiedUpgrade { id: last.id, note });
        }
        tracing::error!(org = %row.slug, operation = last.id, "the note of a pre-open copy cannot be read; the open does not check it");
        None
    }

    /// The first good open after the pre-open copy `copied` of `row`: the copy goes (ruling 31).
    pub(super) async fn upgrade_opened(&self, row: &OrgRow, copied: &CopiedUpgrade) {
        match self.store.set_ended_operation_state(copied.id, UPGRADE_COPIED, UPGRADE_OPENED).await {
            Ok(true) => {
                tracing::info!(org = %row.slug, operation = copied.id, "the first open with the new binary passed; the pre-open copy goes");
                self.remove_upgrade_files(&row.slug, copied.id).await;
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(org = %row.slug, operation = copied.id, error = %error, "the first good open after a pre-open copy was not written; the copy stays");
            }
        }
    }

    /// The first failed open after the pre-open copy `copied` of `row` (ruling 31): the copy comes back, `orgs.binary`
    /// goes back, and the rollout of the copy halts at this org. The caller holds the org lock. A failed restore has one
    /// `error` line: the org keeps the new binary and the copy, and its next open tries again.
    pub(super) async fn upgrade_failed(&self, entry: &Entry, row: &OrgRow, copied: &CopiedUpgrade, reason: &str) {
        let slug = entry.slug.as_str();
        if let Err(error) = self.restore_upgrade(slug, copied).await {
            tracing::error!(org = %slug, operation = copied.id, error = %error, "the first open with the new binary failed, and the pre-open copy did not come back; the next open tries again");
            return;
        }
        if let Err(error) = self.store.set_binary(slug, copied.note.from.as_deref()).await {
            tracing::error!(org = %slug, operation = copied.id, error = %error, "the pre-open copy came back, but the old binary was not set; the next open tries again");
            return;
        }
        // The build of the old binary comes back when it is still there; else the next open builds it again.
        if let (Some(key), Some(hash)) = (copied.note.build.as_deref(), copied.note.hash.as_deref()) {
            match self.builds.restore_build(slug, key, hash).await {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!(org = %slug, build = %key, "the build before the pre-open copy was deleted; the next open builds again");
                }
                Err(error) => {
                    tracing::warn!(org = %slug, build = %key, code = error.code(), "the build before the pre-open copy did not come back; the next open builds again");
                }
            }
        }
        // The copy stays as the copy of a revert ([`super::SNAPSHOT_KEEP`]).
        if let Err(error) = self.store.set_ended_operation_state(copied.id, UPGRADE_COPIED, UPGRADE_REVERTED).await {
            tracing::error!(org = %slug, operation = copied.id, error = %error, "the revert of a pre-open copy was not written");
        }
        tracing::warn!(org = %slug, operation = copied.id, reason = %reason, "the first open with the new binary failed; the pre-open copy came back and the org has its old binary");
        // M-7: `org events` shows the revert, also after the end of its rollout.
        self.event(&row.id, UPGRADE_REVERTED_EVENT, Some(reason)).await;
        let Some(rollout) = copied.note.rollout else { return };
        let now = self.timer.now_ms();
        let detail = format!("halted at the org {slug}: its first open with the new binary failed ({reason})");
        match self.store.set_rollout_org(rollout, &row.id, RolloutOrgState::Reverted, now, Some(&detail)).await {
            Ok(()) | Err(StoreError::UnknownRollout) => {}
            Err(error) => tracing::error!(org = %slug, rollout, error = %error, "the revert of an org of a rollout was not written"),
        }
        match self.store.set_rollout_state(rollout, RolloutState::Halted, now, Some(&detail)).await {
            Ok(()) => tracing::warn!(org = %slug, rollout, "the rollout halts at the org"),
            // A rollout that is done does not change; the org alone went back.
            Err(StoreError::UnknownRollout) => {
                tracing::warn!(org = %slug, rollout, "the rollout of the org is done; only the org went back");
            }
            Err(error) => tracing::error!(org = %slug, rollout, error = %error, "the halt of a rollout was not written"),
        }
    }

    /// Puts the pre-open copy `copied` of `slug` back: each database of [`RESTORABLE`] that the copy does not hold is
    /// removed (with its side files), then the databases of the copy go back into `db/`, then `files/` and `packages/`.
    async fn restore_upgrade(&self, slug: &str, copied: &CopiedUpgrade) -> Result<(), String> {
        self.free_holder(slug).await.map_err(|_| "a shard holds the org and did not close it".to_string())?;
        let pending = self.pending().get(slug).copied();
        if let Some(slot) = pending {
            self.give_pending(slug, slot).await.map_err(|error| format!("the give back: {error}"))?;
        }
        let (org, root, owned) = (self.org_dir(slug), self.settings.root.clone(), slug.to_string());
        let (id, files, trees) = (copied.id, copied.note.files.clone(), copied.note.trees.clone());
        ferrobase_spawn::spawn_blocking(move || {
            // M-6: a database that the new binary made goes, so that the old binary never opens a database that the
            // new binary migrated.
            remove_unlisted_databases(&org, &files)?;
            if !files.is_empty() {
                restore_snapshot(&org, &upgrade_dir(&root, &owned, id).join("db"), &files)?;
            }
            restore_trees(&org.join("data"), &deploy_dir(&root, &owned), &format!("upgrade-{id}"), &trees)
        })
        .await
        .map_err(|error| format!("the restore stopped: {error}"))?
        .map_err(|error| format!("the restore: {error}"))
    }
}

/// The copy of the databases of `<org>/data/db/` (each of [`RESTORABLE`] that is there) into
/// `control/deploy/<slug>/upgrade-<id>/db/` by `ferrobase_backup::copy`, and of `files/` and `packages/` into
/// `upgrade-<id>-<tree>`. Each directory has mode 0700; the database copy goes into `upgrade-<id>.part` and gets its
/// name after its sync.
fn copy_org_files(root: &Path, slug: &str, id: i64, bound: u64) -> std::io::Result<(Vec<String>, Vec<String>)> {
    let data = root.join("orgs").join(slug).join("data");
    let deploy = fsat::open_dir_path_made(&root.join("control").join("deploy"), 0o700)?;
    let slug_path = deploy_dir(root, slug);
    let slug_dir = fsat::open_dir_path_made(&slug_path, 0o700)?;
    fsat::chmod_fd(&slug_dir, 0o700)?;
    // The files that a cut copy of the same id left go first.
    for name in entry_names("upgrade", id) {
        fsat::remove_tree(&slug_dir, std::ffi::OsStr::new(&name))?;
    }
    let name = format!("upgrade-{id}");
    let part_name = format!("{name}.part");
    let (part, part_db) = (slug_path.join(&part_name), slug_path.join(&part_name).join("db"));
    let part_dir = fsat::open_dir_path_made(&part, 0o700)?;
    let db_dir = fsat::open_dir_path_made(&part_db, 0o700)?;
    let mut files = Vec::new();
    for file in RESTORABLE {
        let source = data.join("db").join(file);
        match std::fs::symlink_metadata(&source) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{file} is not a regular file")));
            }
            Ok(_) => {}
        }
        let conn = ferrobase_backup::copy::open_source(&source).map_err(std::io::Error::other)?;
        let (cancel, dest, pacer) = (AtomicBool::new(false), part_db.join(file), ferrobase_backup::copy::SystemPacer);
        let copied = if file == RESTORABLE[0] {
            ferrobase_backup::copy::copy_database(&conn, &dest, &cancel, &pacer, None)
        } else {
            ferrobase_backup::copy::copy_database_without_id(&conn, &dest, &cancel, &pacer)
        };
        copied.map_err(std::io::Error::other)?;
        std::fs::File::open(&dest)?.sync_all()?;
        files.push(file.to_string());
    }
    std::fs::File::from(db_dir).sync_all()?;
    std::fs::File::from(part_dir).sync_all()?;
    nix::fcntl::renameat(&slug_dir, part_name.as_str(), &slug_dir, name.as_str()).map_err(fsat::io_error)?;
    std::fs::File::from(slug_dir).sync_all()?;
    let trees = copy_trees(&data, &slug_path, &name, bound)?;
    std::fs::File::from(fsat::open_dir_path(&slug_path)?).sync_all()?;
    std::fs::File::from(deploy).sync_all()?;
    Ok((files, trees))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::upgrade_failure;

    /// I-2: each refusal that a shard of the new key gives is a verdict on the binary; the other refusals are not.
    #[test]
    fn the_refusals_that_are_a_verdict_on_the_binary() {
        let verdicts =
            ["open_failed", "shard_refused", "no_answer", "shard_ended", "prebuilt_mismatch", "no_shard", "build_failed:compile_failed"];
        let others = ["back_off", "store", "held", "helper_lost", "give_failed", "operation", "org_files", "no_room", "no_build"];
        let all: Vec<&str> = verdicts.iter().chain(others.iter()).copied().collect();
        let found: BTreeSet<&str> = all.into_iter().filter(|reason| upgrade_failure(reason)).collect();
        assert_eq!(found, BTreeSet::from(verdicts));
    }
}
