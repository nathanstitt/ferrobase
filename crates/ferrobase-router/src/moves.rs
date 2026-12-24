//! The moves of an org between shards (plan 9-3, rulings 24-27; checklist 1, 2, 3, 20, 23).
//!
//! A move takes a place of `router.moves.concurrency` first (ruling 27), then the org lock (checklist 1), and runs in
//! this order:
//!
//! 1. The org must be open in its shard S (ruling 26: a closed org is never moved; its next open places it). A named
//!    target must be another shard that runs, does not drain and can take the org (its key, its kind of shard, room),
//!    and the org must have no operation with no end.
//! 2. The `move` row of the operation is written (checklist 23: before read-only goes on).
//! 3. The route becomes `Moving`: each new request waits for the end of the move, as for an open (ruling 25).
//! 4. `POST /org/read-only {on: true}` and `POST /org/snapshot` into `orgs/<slug>/tmp/move/` on S. A failure of one
//!    turns read-only off again and keeps the org open in S ([`MoveOutcome::KeptOld`]).
//! 5. The requests in flight to S end (at most [`DRAIN`] on the router's timer; checklist 3).
//! 6. The close in S with the drain [`DRAIN`]. The open in the target starts only after S answered the close, or after
//!    S ended (checklist 2): a close with no answer waits up to [`END_WAIT`] for the end of S; with no end the org stays
//!    with S ([`MoveError::SourceHolds`]). A close that S refuses leaves the org with S too.
//! 7. The directory goes back to the router's uid, and the open in the target T (it builds first when its stamp
//!    changed, in the pool of the builds). When that open fails, the org opens again in a shard of its key
//!    ([`MoveOutcome::Reverted`]); when that fails too, the org is closed and the row ends `failed`.
//!
//! Part 2 of the moves (plan 9-3, Task 9b) adds the snapshot directory below `control/deploy/`, the restore of the
//! snapshot before the second open (and an org that stays `Unavailable` when that open fails), and the resolution of a
//! cut move at the start of the router.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;

use super::{Closed, DRAIN, Entry, Inner, LifeEvent, Lifecycle, OpenOrg, Opener, Route, end_kind};
use crate::{
    place::ShardChoice,
    supervise::{ShardHandle, ShardRefusal},
};

/// The longest wait for the end of a source shard that did not answer the close of a move (checklist 2).
pub const END_WAIT: Duration = Duration::from_secs(30);

/// The kind of the operation row of a move.
pub const MOVE_KIND: &str = "move";

/// The end state of a move whose org is open in the target.
pub const MOVE_DONE: &str = "done";

/// The end state of a move whose org stayed open in its shard.
pub const MOVE_KEPT_OLD: &str = "kept_old";

/// The end state of a move whose org opened again in a shard of its key after the open in the target failed.
pub const MOVE_REVERTED: &str = "reverted";

/// The end state of a move that left the org closed: its source shard holds it (a close that it refused or did not
/// answer), read-only did not go off, or the open in the target and the second open failed.
pub const MOVE_FAILED: &str = "failed";

/// The directory of the snapshot of a move, below `orgs/<slug>/` (ruling 24 (b)).
pub const SNAPSHOT_DIR: &str = "tmp/move";

/// Where a move takes an org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A shard of the key of the org that the placement picks, not the shard of the org now; a new shard can start.
    Placement,
    /// The running shard with this name, of the key of the org.
    Shard(String),
}

/// Where a move takes an org, inside the lifecycle.
#[derive(Debug, Clone)]
pub(super) enum Dest {
    /// [`Target::Placement`].
    Placement,
    /// [`Target::Shard`].
    Named(String),
    /// Each shard of the key, also the source (a plan change: it applies the new plan, not a new place).
    Any,
}

impl From<Target> for Dest {
    fn from(target: Target) -> Dest {
        match target {
            Target::Placement => Dest::Placement,
            Target::Shard(name) => Dest::Named(name),
        }
    }
}

/// How a move ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    /// The org is open in the target.
    Done,
    /// The org stayed open in its shard: read-only or the snapshot failed, and read-only is off again.
    KeptOld,
    /// The open in the target failed; the org is open again in a shard of its key.
    Reverted,
}

impl MoveOutcome {
    /// The fixed code of the outcome: `done`, `kept_old` or `reverted`.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            MoveOutcome::Done => MOVE_DONE,
            MoveOutcome::KeptOld => MOVE_KEPT_OLD,
            MoveOutcome::Reverted => MOVE_REVERTED,
        }
    }
}

/// Why a move did not run or did not end. Its text names no secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoveError {
    /// The org is not open (ruling 26: a closed org is never moved).
    #[error("the org is not open; a closed org is not moved, its next open places it")]
    NotOpen,
    /// The root helper is lost or recovers.
    #[error("the root helper is lost or recovers; try the move again later")]
    Halted,
    /// The target is the shard of the org.
    #[error("the target is the shard of the org")]
    SameShard,
    /// No shard with the name of the target runs, or it drains.
    #[error("no shard with this name runs, or it drains")]
    UnknownShard,
    /// The named shard runs, but it cannot take the org: another key (app or binary), a shard of one org of another
    /// plan kind, or no room.
    #[error("the named shard cannot take this org: another key, a shard of one other org, or no room")]
    WrongShard,
    /// The org has an operation with no end.
    #[error("an operation of the org has no end")]
    Busy,
    /// The store cannot be read or written.
    #[error("the store failed: {0}")]
    Store(String),
    /// The source shard refused the close: it holds the org (with read-only on) until a later close or its end.
    #[error("the source shard refused the close: {0}")]
    CloseRefused(String),
    /// The source shard did not answer the close and did not end in [`END_WAIT`]: it holds the org.
    #[error("the source shard did not answer the close and did not end; it holds the org")]
    SourceHolds,
    /// Read-only did not go off again after a failed step; the org was closed in its shard, so its next open is
    /// writable.
    #[error("read-only did not go off again; the org is closed")]
    ReadOnlyStuck,
    /// The open in the target and the second open failed: the org is closed, and its next request opens it.
    #[error("the org did not open in the target or again in a shard of its key; it is closed")]
    Unavailable,
    /// The task of the move stopped (the router stops).
    #[error("the move stopped: {0}")]
    Stopped(String),
}

impl MoveError {
    /// The fixed code of the error.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            MoveError::NotOpen => "not_open",
            MoveError::Halted => "halted",
            MoveError::SameShard => "same_shard",
            MoveError::UnknownShard => "unknown_shard",
            MoveError::WrongShard => "wrong_shard",
            MoveError::Busy => "busy",
            MoveError::Store(_) => "store",
            MoveError::CloseRefused(_) => "close_refused",
            MoveError::SourceHolds => "source_holds",
            MoveError::ReadOnlyStuck => "read_only_stuck",
            MoveError::Unavailable => "unavailable",
            MoveError::Stopped(_) => "stopped",
        }
    }

    /// The HTTP status of the error in an admin answer.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            MoveError::NotOpen | MoveError::Busy | MoveError::WrongShard => 409,
            MoveError::SameShard => 400,
            MoveError::UnknownShard => 404,
            MoveError::Store(_) => 500,
            _ => 503,
        }
    }
}

/// What a drain did (ruling 26).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DrainOutcome {
    /// The orgs that left the shard, in order.
    pub moved: Vec<String>,
    /// The orgs that the shard still holds.
    pub stayed: Vec<String>,
    /// True when the shard held no org at the end and was stopped.
    pub stopped: bool,
}

impl Lifecycle {
    /// Moves the open org `slug` to `target` (ruling 24), on its own task: a caller that goes away does not stop it
    /// half way. It waits for a place of `router.moves.concurrency`, then for the org lock.
    ///
    /// # Errors
    ///
    /// A [`MoveError`].
    pub async fn move_org(&self, slug: &str, target: Target) -> Result<MoveOutcome, MoveError> {
        let (inner, slug) = (Arc::clone(&self.inner), slug.to_string());
        let task = ferrobase_spawn::spawn(async move {
            let _place = inner.move_place(&slug).await;
            let entry = inner.entry(&slug);
            let _org = entry.lock.lock().await;
            inner.move_locked(&entry, Dest::from(target)).await
        });
        task.await.map_err(|error| MoveError::Stopped(error.to_string()))?
    }

    /// `shard drain <name>` (ruling 26): from now on the shard gets no new org; each org that it holds moves to another
    /// shard of its key, one at a time; a closed org that it still holds is closed there. When it holds no org at the
    /// end, it is stopped. An org that stays keeps the shard running, and the shard keeps draining. The drain runs on its
    /// own task: a caller that goes away does not stop it between two orgs.
    ///
    /// # Errors
    ///
    /// [`MoveError::UnknownShard`] when no running shard has the name.
    pub async fn drain_shard(&self, name: &str) -> Result<DrainOutcome, MoveError> {
        let Some((handle, orgs)) = self.inner.placement.drain(name) else { return Err(MoveError::UnknownShard) };
        let lifecycle = self.clone();
        let task = ferrobase_spawn::spawn(async move { lifecycle.drain_orgs(handle, orgs).await });
        task.await.map_err(|error| MoveError::Stopped(error.to_string()))
    }

    /// The moves of the orgs `orgs` of the draining shard `handle`, then its stop when it holds no org.
    async fn drain_orgs(&self, handle: ShardHandle, orgs: BTreeSet<String>) -> DrainOutcome {
        let name = handle.name.as_str();
        tracing::info!(shard = %name, orgs = orgs.len(), "the shard drains: its orgs move to other shards");
        let mut moved = Vec::new();
        for slug in orgs {
            match self.move_org(&slug, Target::Placement).await {
                Err(MoveError::NotOpen) => {
                    // A close that failed before can leave the org with the shard: the close frees it there.
                    if let Err(error) = self.close(&slug).await {
                        tracing::warn!(org = %slug, shard = %name, error = %error, "a closed org of a shard that drains was not freed there");
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(org = %slug, shard = %name, code = error.code(), error = %error, "an org of a shard that drains did not move");
                }
            }
            if !self.inner.placement.holds(&slug, handle.generation) {
                moved.push(slug);
            }
        }
        let stayed: Vec<String> = self.inner.placement.orgs_of(handle.generation).unwrap_or_default().into_iter().collect();
        let stopped = stayed.is_empty();
        if stopped {
            self.inner.shards.stop(&handle).await;
            tracing::info!(shard = %name, "the shard drained and stops");
        } else {
            tracing::warn!(shard = %name, stayed = ?stayed, "the shard did not drain: orgs stay in it");
        }
        DrainOutcome { moved, stayed, stopped }
    }
}

impl Inner {
    /// A place of `router.moves.concurrency` for a move of `slug` (ruling 27).
    pub(super) async fn move_place(&self, slug: &str) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = Arc::clone(&self.moves).try_acquire_owned() {
            self.emit(|| LifeEvent::MoveRuns { slug: slug.to_string() });
            return Some(permit);
        }
        self.emit(|| LifeEvent::MoveWaits { slug: slug.to_string() });
        // The semaphore is never closed.
        Arc::clone(&self.moves).acquire_owned().await.ok()
    }

    /// The open org of `entry`, when its route is open and its shard runs.
    pub(super) fn open_now(&self, entry: &Entry) -> Option<Arc<OpenOrg>> {
        match &entry.state().route {
            Route::Open(open) if !open.handle.has_ended() => Some(Arc::clone(open)),
            _ => None,
        }
    }

    /// Sets the open route of `entry` to `Moving` and gives the open org; `None`, and no change, when it is not open.
    pub(super) fn begin_move(&self, entry: &Entry) -> Option<Arc<OpenOrg>> {
        let open = {
            let mut state = entry.state();
            let open = match &state.route {
                Route::Open(open) if !open.handle.has_ended() => Arc::clone(open),
                _ => return None,
            };
            // The poll of the events goes on: the org is still open in its shard until the close.
            state.route = Route::Moving;
            open
        };
        entry.changed.send_modify(|count| *count = count.wrapping_add(1));
        Some(open)
    }

    /// The move of the org of `entry` to `dest`; the caller holds a place of the moves and the org lock.
    pub(super) async fn move_locked(&self, entry: &Entry, dest: Dest) -> Result<MoveOutcome, MoveError> {
        let slug = entry.slug.as_str();
        if self.halted() {
            return Err(MoveError::Halted);
        }
        let Some(source) = self.open_now(entry).map(|open| open.handle.clone()) else { return Err(MoveError::NotOpen) };
        let choice = match dest {
            Dest::Any => ShardChoice::Any,
            Dest::Placement => ShardChoice::Except(source.generation),
            Dest::Named(name) if name == source.name => return Err(MoveError::SameShard),
            Dest::Named(name) if !self.placement.runs(&name) => return Err(MoveError::UnknownShard),
            Dest::Named(name) => ShardChoice::Named(name),
        };
        let row = match self.store.org_by_slug(slug).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(MoveError::NotOpen),
            Err(error) => return Err(MoveError::Store(error.code().to_string())),
        };
        // A named shard must take the org (its key, its kind of shard, room) before the row and before read-only.
        if let ShardChoice::Named(name) = &choice {
            let shared = self.settings.plans.get(&row.plan).map(|plan| plan.shared);
            if !shared.is_some_and(|shared| self.placement.fits(name, &row, shared)) {
                return Err(MoveError::WrongShard);
            }
        }
        match self.store.has_open_operation(&row.id).await {
            Ok(false) => {}
            Ok(true) => return Err(MoveError::Busy),
            Err(error) => return Err(MoveError::Store(error.code().to_string())),
        }
        // Checklist 23: the row comes before read-only goes on.
        let id = self
            .store
            .start_operation(&row.id, MOVE_KIND, self.timer.now_ms())
            .await
            .map_err(|error| MoveError::Store(error.code().to_string()))?;
        let Some(open) = self.begin_move(entry) else {
            self.end_move(slug, id, MOVE_FAILED, "the org closed before the move began").await;
            return Err(MoveError::NotOpen);
        };
        tracing::info!(org = %slug, shard = %source.name, "the org moves");
        let client = source.client(Arc::clone(&self.timer));
        let on = client.read_only(slug, true).await;
        let step = match &on {
            Ok(_) => client.snapshot(slug, &self.org_dir(slug).join(SNAPSHOT_DIR)).await.map(|_| ()),
            Err(error) => Err(error.clone()),
        };
        if let Err(error) = step {
            tracing::warn!(org = %slug, shard = %source.name, error = %error, "a step of the move before the close failed; the org stays in its shard");
            let refused = matches!(on, Err(ShardRefusal::Refused { .. }));
            return self.keep_old(entry, open, id, refused).await;
        }
        self.wait_drained(entry).await;
        open.stop_events();
        self.close_source(entry, &open, id).await?;
        drop(open);
        // A failed give back has its line, and the org is pending: the open below gives the directory back first.
        let _ = self.release(slug, &source).await;
        match self.open_locked(entry, Opener::OwnOperation, &choice).await {
            Ok(parts) => {
                let shard = parts.handle.name.clone();
                self.set_open(entry, parts);
                self.end_move(slug, id, MOVE_DONE, "").await;
                tracing::info!(org = %slug, from = %source.name, to = %shard, "the org moved");
                Ok(MoveOutcome::Done)
            }
            Err(error) => {
                tracing::warn!(org = %slug, error = %error, "the open of the moving org in its target failed; it opens again in a shard of its key");
                match self.open_locked(entry, Opener::OwnOperation, &ShardChoice::Any).await {
                    Ok(parts) => {
                        self.set_open(entry, parts);
                        self.end_move(slug, id, MOVE_REVERTED, "the open in the target failed").await;
                        Ok(MoveOutcome::Reverted)
                    }
                    Err(again) => {
                        entry.set(Route::Closed);
                        tracing::error!(org = %slug, error = %again, "the moving org did not open in its target or again; it is closed, and its next request opens it");
                        self.end_move(slug, id, MOVE_FAILED, "the open in the target and the second open failed").await;
                        Err(MoveError::Unavailable)
                    }
                }
            }
        }
    }

    /// The org stays in its shard after a failed step before the close: read-only goes off again and the route is open
    /// again. When read-only does not go off (and it may be on: the first step was not refused), the org is closed in
    /// its shard, so that its next open is writable.
    async fn keep_old(&self, entry: &Entry, open: Arc<OpenOrg>, id: i64, on_refused: bool) -> Result<MoveOutcome, MoveError> {
        let slug = entry.slug.as_str();
        let client = open.handle.client(Arc::clone(&self.timer));
        match client.read_only(slug, false).await {
            Ok(_) => {}
            Err(error) if !on_refused => {
                tracing::error!(org = %slug, shard = %open.handle.name, error = %error, "read-only did not go off after a failed move; the org is closed in its shard");
                open.stop_events();
                entry.set(Route::Closing);
                let closed = self.close_in(slug, &open.handle).await;
                entry.set(Route::Closed);
                match closed {
                    Ok(closed) => {
                        self.event(&open.id, close_kind(&closed), Some(&open.handle.name)).await;
                        // A failed give back has its line and keeps the slot taken.
                        let _ = self.release(slug, &open.handle).await;
                    }
                    Err(error) => {
                        tracing::error!(org = %slug, shard = %open.handle.name, error = %error, "the shard did not close the org; it holds the org until a later close or its end");
                        self.placement.failed(slug);
                    }
                }
                self.end_move(slug, id, MOVE_FAILED, "read-only did not go off").await;
                return Err(MoveError::ReadOnlyStuck);
            }
            Err(error) => {
                tracing::info!(org = %slug, error = %error, "read-only was refused, and its off was refused too");
            }
        }
        entry.set(Route::Open(open));
        self.end_move(slug, id, MOVE_KEPT_OLD, "a step before the close failed").await;
        Ok(MoveOutcome::KeptOld)
    }

    /// Waits until no request is in flight to the org of `entry` (checklist 3), at most [`DRAIN`] on the router's timer.
    async fn wait_drained(&self, entry: &Entry) {
        if entry.state().requests == 0 {
            return;
        }
        let bound = self.timer.sleep(DRAIN);
        tokio::pin!(bound);
        loop {
            let drained = entry.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            let requests = entry.state().requests;
            if requests == 0 {
                return;
            }
            tokio::select! {
                () = &mut drained => {}
                () = &mut bound => {
                    tracing::info!(org = %entry.slug, requests, "requests to the moving org are still in flight after the drain; the close goes on");
                    return;
                }
            }
        }
    }

    /// The close of the moving org `open` in its source shard (checklist 2). `Ok` when the shard answered the close or
    /// ended; then the target may open. A close that the shard refused, or a close with no answer and no end of the
    /// shard in [`END_WAIT`], leaves the org with the shard: the route is closed and the row ends `failed`.
    async fn close_source(&self, entry: &Entry, open: &OpenOrg, id: i64) -> Result<(), MoveError> {
        let slug = entry.slug.as_str();
        let source = &open.handle;
        let error = match self.close_in(slug, source).await {
            Ok(closed) => {
                self.event(&open.id, close_kind(&closed), Some(&source.name)).await;
                return Ok(());
            }
            Err(error) => error,
        };
        if let ShardRefusal::Refused { code, .. } = &error {
            tracing::error!(org = %slug, shard = %source.name, code = %code, "the source shard refused the close of the moving org; it holds the org");
            let code = code.clone();
            return Err(self.left_with_source(entry, id, MoveError::CloseRefused(code)).await);
        }
        tracing::warn!(org = %slug, shard = %source.name, error = %error, "the close of the moving org has no answer; the move waits for the end of the source shard");
        let wait = self.timer.sleep(END_WAIT);
        tokio::select! {
            biased;
            exit = source.ended() => {
                self.event(&open.id, end_kind(&exit), Some(&source.name)).await;
                Ok(())
            }
            () = wait => {
                tracing::error!(org = %slug, shard = %source.name, "the source shard did not answer the close and did not end; it holds the org");
                Err(self.left_with_source(entry, id, MoveError::SourceHolds).await)
            }
        }
    }

    /// The org stays with its source shard after a failed close: the route is closed, the failure counts for its
    /// back-off (M6), and the row ends `failed`. Gives `error`.
    async fn left_with_source(&self, entry: &Entry, id: i64, error: MoveError) -> MoveError {
        entry.set(Route::Closed);
        self.placement.failed(&entry.slug);
        self.end_move(&entry.slug, id, MOVE_FAILED, error.code()).await;
        error
    }

    /// Ends the move row `id` of `slug` with `state` and the note `note` (none when empty); a failure has its line.
    async fn end_move(&self, slug: &str, id: i64, state: &str, note: &str) {
        let detail = (!note.is_empty()).then(|| json!({ "note": note }).to_string());
        if let Err(error) = self.store.end_operation(id, state, self.timer.now_ms(), detail.as_deref()).await {
            tracing::error!(org = %slug, operation = id, state, error = %error, "the end of a move cannot be written; the org does not open until it is");
        }
    }
}

/// The kind of the event of a close of a moving org.
fn close_kind(closed: &Closed) -> &'static str {
    match closed {
        Closed::Done => "close",
        Closed::Ended(exit) => end_kind(exit),
    }
}
