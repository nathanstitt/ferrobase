//! The rollouts of a new binary (plan 9-3, rulings 30-32; checklist 6 and 24).
//!
//! A rollout takes its pending orgs in the order of their slugs, at most `parallel` at one time: an open org moves to a
//! shard of the key with the new binary, a closed org gets the pre-open copy and the new binary
//! ([`Lifecycle::upgrade_org`]). `orgs.binary` of an org changes only when its step is done. The first org whose step
//! did not pass halts the rollout, with its slug in the detail; an org of the same batch ends its step first, so no org
//! stays `Moving`. An org that has the binary already passes with no step, and an org that is archived or purged fails
//! with no step and does not halt the rollout. At most one rollout is active or halted (the index `rollouts_open` of
//! the store), and one run of it goes at a time.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ferrobase_sync::time::Timer;
use serde_json::{Value, json};

use crate::{
    binaries::BinaryHash,
    lifecycle::{Lifecycle, MoveError, MoveOutcome, UpgradeStep},
    privileged::Privileged,
    settings::RouterSettings,
    store::{OrgRow, OrgStatus, RolloutOrgRow, RolloutOrgState, RolloutRow, RolloutState, Store, StoreError},
};

/// The default of `--parallel` (ruling 30); never above `router.moves.concurrency`.
pub const DEFAULT_PARALLEL: u32 = 2;

/// `router upgrade start`: the binary, the most orgs at one time, and the slugs of the orgs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RolloutStart {
    /// The SHA-256 in lower hex of a binary of `bin/`.
    pub binary: String,
    /// The most orgs that move at one time; `None`: 2, at most `router.moves.concurrency`.
    #[serde(default)]
    pub parallel: Option<u32>,
    /// The slugs of the orgs; `None`: each `active` org with another binary.
    #[serde(default)]
    pub orgs: Option<Vec<String>>,
}

/// Why an op of a rollout was refused. Its text names no secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {text}")]
pub struct RolloutError {
    code: &'static str,
    status: u16,
    text: String,
}

impl RolloutError {
    /// The error with the code `code`, the HTTP status `status` and the text `text`.
    fn new(code: &'static str, status: u16, text: impl Into<String>) -> RolloutError {
        RolloutError { code, status, text: text.into() }
    }

    /// The fixed code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The HTTP status of the error in an admin answer.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }
}

/// The error of a failed write or read of the store.
fn store_error(error: &StoreError) -> RolloutError {
    match error {
        StoreError::RolloutActive => RolloutError::new("rollout_active", 409, "another rollout is active or halted"),
        StoreError::UnknownOrg => RolloutError::new("unknown_org", 404, "no org has this id"),
        StoreError::UnknownRollout => RolloutError::new("unknown_rollout", 404, "no rollout is open"),
        other => RolloutError::new("store", 500, other.to_string()),
    }
}

/// The rollouts of a router. A clone shares them.
#[derive(Clone)]
pub struct Rollouts {
    store: Store,
    lifecycle: Lifecycle,
    privileged: Arc<Privileged>,
    settings: Arc<RouterSettings>,
    timer: Arc<dyn Timer>,
    /// Held by the run of [`Rollouts::run_until_idle`] (I-1): a second run (a resume, a new start) waits for it, and
    /// then reads the state of the rollout again.
    run: Arc<tokio::sync::Mutex<()>>,
    /// The count of the runs that waited for the run before them (a test seam).
    #[cfg(feature = "test-support")]
    waits: Arc<tokio::sync::watch::Sender<usize>>,
}

impl std::fmt::Debug for Rollouts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rollouts").finish_non_exhaustive()
    }
}

/// What the step of one org gave: its state in the rollout, and the note of a step that did not pass.
fn step_state(slug: &str, result: &Result<UpgradeStep, MoveError>) -> (RolloutOrgState, Option<String>) {
    match result {
        Ok(UpgradeStep::Moved(MoveOutcome::Done) | UpgradeStep::Copied) => (RolloutOrgState::Passed, None),
        Ok(UpgradeStep::Moved(outcome)) => {
            (RolloutOrgState::Reverted, Some(format!("halted at the org {slug}: its move ended {}", outcome.code())))
        }
        Err(error) => (RolloutOrgState::Failed, Some(format!("halted at the org {slug}: {} ({error})", error.code()))),
    }
}

impl Rollouts {
    /// The rollouts over `store` and `lifecycle`.
    #[must_use]
    pub fn new(
        store: Store,
        lifecycle: Lifecycle,
        privileged: Arc<Privileged>,
        settings: Arc<RouterSettings>,
        timer: Arc<dyn Timer>,
    ) -> Rollouts {
        Rollouts {
            store,
            lifecycle,
            privileged,
            settings,
            timer,
            run: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(feature = "test-support")]
            waits: Arc::new(tokio::sync::watch::channel(0).0),
        }
    }

    /// The count of the runs that waited for the run before them (a test seam).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn run_waits(&self) -> tokio::sync::watch::Receiver<usize> {
        self.waits.subscribe()
    }

    /// `router upgrade start` (ruling 30): the `active` rollout and one `pending` row for each org. The caller then runs
    /// [`Rollouts::run_until_idle`] on its own task.
    ///
    /// # Errors
    ///
    /// `invalid_binary`; `invalid_parallel` (0, or above `router.moves.concurrency`); `empty_orgs`; `unknown_org`;
    /// `org_not_active` for an org of the list that is not `active`;
    /// `unknown_binary` when the root helper does not list the binary (ruling 32); `rollout_active`; a failure of the
    /// store or of the helper. A refusal writes no row.
    pub async fn start(&self, start: RolloutStart) -> Result<i64, RolloutError> {
        let binary = BinaryHash::parse(&start.binary)
            .ok_or_else(|| RolloutError::new("invalid_binary", 400, "the binary is no SHA-256 in lower hex"))?;
        let most = u32::try_from(self.settings.moves.concurrency).unwrap_or(u32::MAX);
        let parallel = start.parallel.unwrap_or_else(|| DEFAULT_PARALLEL.min(most));
        if parallel == 0 || parallel > most {
            return Err(RolloutError::new(
                "invalid_parallel",
                400,
                format!("parallel is 1 to router.moves.concurrency ({most}), not {parallel}"),
            ));
        }
        let orgs = self.org_ids(start.orgs.as_deref(), &binary).await?;
        if orgs.is_empty() {
            return Err(RolloutError::new("empty_orgs", 400, "the rollout has no org"));
        }
        let listed = self.privileged.list_binaries().await.map_err(|error| RolloutError::new("helper", 503, error.to_string()))?;
        if !listed.contains(&binary) {
            return Err(RolloutError::new("unknown_binary", 400, "bin/ has no binary of this hash that passes its checks"));
        }
        let id =
            self.store.start_rollout(binary.as_str(), parallel, &orgs, self.timer.now_ms()).await.map_err(|error| store_error(&error))?;
        tracing::info!(rollout = id, binary = %binary, parallel, orgs = orgs.len(), "a rollout starts");
        Ok(id)
    }

    /// The ids of the orgs of a start: the orgs of `slugs`, each `active` (M-10: else `org_not_active`), or each
    /// `active` org whose binary is not `binary`. An org of `slugs` that has `binary` already passes with no step.
    async fn org_ids(&self, slugs: Option<&[String]>, binary: &BinaryHash) -> Result<Vec<String>, RolloutError> {
        let Some(slugs) = slugs else {
            let orgs = self.store.orgs().await.map_err(|error| store_error(&error))?;
            return Ok(orgs
                .into_iter()
                .filter(|org| org.status == OrgStatus::Active && org.binary.as_deref() != Some(binary.as_str()))
                .map(|org| org.id)
                .collect());
        };
        let mut ids = BTreeSet::new();
        for slug in slugs {
            match self.store.org_by_slug(slug).await {
                Ok(Some(org)) if org.status == OrgStatus::Active && !org.purged => {
                    ids.insert(org.id);
                }
                Ok(Some(org)) => {
                    return Err(RolloutError::new("org_not_active", 409, format!("the org {slug} is {}, not active", org.status.as_str())));
                }
                Ok(None) => return Err(RolloutError::new("unknown_org", 404, format!("no org has the slug {slug}"))),
                Err(error) => return Err(store_error(&error)),
            }
        }
        Ok(ids.into_iter().collect())
    }

    /// The task of the active rollout: takes its pending orgs, at most `parallel` at one time, until none is pending
    /// (the rollout is then `done`) or the rollout is not active (halted). A failure of the store has one `error` line
    /// and ends the run, and the rollout stays `active`: a `halt` and a `resume` of the operator (or the next start of
    /// the router) run it again. One run goes at a time (I-1): a run that starts while another one
    /// goes waits for it, and then reads the state again (a resume during a run is not lost: the run reads the state
    /// after each batch).
    pub async fn run_until_idle(&self) {
        let _run = match self.run.try_lock() {
            Ok(run) => run,
            Err(_) => {
                #[cfg(feature = "test-support")]
                self.waits.send_modify(|count| *count += 1);
                self.run.lock().await
            }
        };
        loop {
            let rollout = match self.store.open_rollout().await {
                Ok(Some(rollout)) if rollout.state == RolloutState::Active => rollout,
                Ok(_) => return,
                Err(error) => {
                    tracing::error!(error = %error, "the store cannot read the open rollout; the rollout waits for a resume");
                    return;
                }
            };
            if !self.run_batch(&rollout).await {
                return;
            }
        }
    }

    /// One batch of the rollout `rollout`; false when the run ends (the rollout is done or halted, or the store failed).
    async fn run_batch(&self, rollout: &RolloutRow) -> bool {
        let (rows, orgs) = match self.rows_and_orgs(rollout.id).await {
            Ok(found) => found,
            Err(error) => {
                tracing::error!(rollout = rollout.id, error = %error, "the store cannot read the orgs of the rollout; it waits for a resume");
                return false;
            }
        };
        let mut pending: Vec<(String, String)> = Vec::new();
        for row in rows.iter().filter(|row| row.state == RolloutOrgState::Pending) {
            // M-11: an org that is gone gets no step; M-10: nor does an org that has the binary already.
            let skip = match orgs.get(&row.org) {
                None => Some((RolloutOrgState::Failed, "the org is gone")),
                Some(org) if org.purged || matches!(org.status, OrgStatus::Archived | OrgStatus::Purging) => {
                    Some((RolloutOrgState::Failed, "the org is gone (archived or purged)"))
                }
                Some(org) if org.binary.as_deref() == Some(rollout.binary.as_str()) => {
                    Some((RolloutOrgState::Passed, "the org has the binary already"))
                }
                Some(org) => {
                    pending.push((org.slug.clone(), org.id.clone()));
                    None
                }
            };
            if let Some((state, detail)) = skip {
                tracing::info!(rollout = rollout.id, org = %row.org, state = state.as_str(), detail, "an org of the rollout gets no step");
                if !self.set_org(rollout.id, &row.org, state, Some(detail)).await {
                    return false;
                }
            }
        }
        if pending.is_empty() {
            self.set_state(rollout.id, RolloutState::Done, Some("each org ended its step")).await;
            tracing::info!(rollout = rollout.id, "the rollout is done");
            return false;
        }
        pending.sort();
        let batch: Vec<(String, String)> = pending.into_iter().take(usize::try_from(rollout.parallel).unwrap_or(1)).collect();
        let to = BinaryHash::parse(&rollout.binary);
        let mut steps = Vec::new();
        let mut stopped = false;
        for (slug, org) in batch {
            if !self.set_org(rollout.id, &org, RolloutOrgState::Running, None).await {
                // I-1: the steps that started already end, and their states are written, before the run ends.
                stopped = true;
                break;
            }
            let (lifecycle, owned, to, id) = (self.lifecycle.clone(), slug.clone(), to.clone(), rollout.id);
            let task = ferrobase_spawn::spawn(async move { lifecycle.upgrade_org(&owned, to, Some(id)).await });
            steps.push((slug, org, task));
        }
        let mut halt = None;
        for (slug, org, task) in steps {
            let result = task.await.unwrap_or_else(|error| Err(MoveError::Stopped(error.to_string())));
            let (state, note) = step_state(&slug, &result);
            tracing::info!(rollout = rollout.id, org = %slug, state = state.as_str(), "a step of the rollout ended");
            self.set_org(rollout.id, &org, state, note.as_deref()).await;
            if halt.is_none() {
                halt = note;
            }
        }
        if let Some(detail) = halt {
            tracing::warn!(rollout = rollout.id, detail = %detail, "the rollout halts");
            self.set_state(rollout.id, RolloutState::Halted, Some(&detail)).await;
            return false;
        }
        !stopped
    }

    /// The org rows of the rollout `id`, and the row of each org, by id.
    async fn rows_and_orgs(&self, id: i64) -> Result<(Vec<RolloutOrgRow>, BTreeMap<String, OrgRow>), StoreError> {
        let rows = self.store.rollout_orgs(id).await?;
        let orgs = self.store.orgs().await?.into_iter().map(|org| (org.id.clone(), org)).collect();
        Ok((rows, orgs))
    }

    /// Sets the state of the org `org` of the rollout `id`; false when the rollout is done or the store failed (one
    /// line).
    async fn set_org(&self, id: i64, org: &str, state: RolloutOrgState, detail: Option<&str>) -> bool {
        match self.store.set_rollout_org(id, org, state, self.timer.now_ms(), detail).await {
            Ok(()) => true,
            Err(StoreError::UnknownRollout) => {
                tracing::info!(rollout = id, org = %org, "the rollout ended; its org rows do not change");
                false
            }
            Err(error) => {
                tracing::error!(rollout = id, org = %org, error = %error, "the state of an org of the rollout was not written");
                false
            }
        }
    }

    /// Sets the state of the rollout `id`; a failure has one `error` line.
    async fn set_state(&self, id: i64, state: RolloutState, detail: Option<&str>) {
        if let Err(error) = self.store.set_rollout_state(id, state, self.timer.now_ms(), detail).await {
            tracing::error!(rollout = id, state = state.as_str(), error = %error, "the state of the rollout was not written");
        }
    }

    /// The start of the router (checklist 24), after the cut operations ended: each org row that a stop left `running`
    /// is `passed` when the org has the new binary, else `pending` again. The caller then runs
    /// [`Rollouts::run_until_idle`] on its own task.
    pub async fn resume_after_start(&self) {
        let rollout = match self.store.open_rollout().await {
            Ok(Some(rollout)) => rollout,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the open rollout at the start");
                return;
            }
        };
        let rows = match self.store.rollout_orgs(rollout.id).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(rollout = rollout.id, error = %error, "the store cannot read the orgs of the rollout at the start");
                return;
            }
        };
        let orgs = match self.store.orgs().await {
            Ok(orgs) => orgs,
            Err(error) => {
                tracing::error!(rollout = rollout.id, error = %error, "the store cannot read the orgs at the start");
                return;
            }
        };
        for row in rows.into_iter().filter(|row| row.state == RolloutOrgState::Running) {
            let has_new = orgs.iter().any(|org| org.id == row.org && org.binary.as_deref() == Some(rollout.binary.as_str()));
            let state = if has_new { RolloutOrgState::Passed } else { RolloutOrgState::Pending };
            tracing::warn!(rollout = rollout.id, org = %row.org, state = state.as_str(), "a step of the rollout that a stop cut is resolved");
            self.set_org(rollout.id, &row.org, state, Some("the router stopped during the step")).await;
        }
    }

    /// `router upgrade status`: the open rollout (or else the last one) and the state of each of its orgs.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn status(&self) -> Result<Value, RolloutError> {
        let rollout = match self.store.open_rollout().await.map_err(|error| store_error(&error))? {
            Some(rollout) => Some(rollout),
            None => self.store.rollouts().await.map_err(|error| store_error(&error))?.into_iter().max_by_key(|rollout| rollout.id),
        };
        let Some(rollout) = rollout else { return Ok(json!({ "rollout": null })) };
        let (rows, orgs) = self.rows_and_orgs(rollout.id).await.map_err(|error| store_error(&error))?;
        let orgs: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "slug": orgs.get(&row.org).map(|org| org.slug.as_str()),
                    "state": row.state.as_str(),
                    "fromBinary": row.from_binary,
                    "detail": row.detail,
                })
            })
            .collect();
        Ok(json!({
            "rollout": {
                "id": rollout.id,
                "binary": rollout.binary,
                "state": rollout.state.as_str(),
                "parallel": rollout.parallel,
                "startedAt": rollout.started_at,
                "endedAt": rollout.ended_at,
                "detail": rollout.detail,
            },
            "orgs": orgs,
        }))
    }

    /// `router upgrade halt`: the active rollout is `halted`; a step that runs ends first.
    ///
    /// # Errors
    ///
    /// `no_active_rollout`; a failure of the store.
    pub async fn halt(&self) -> Result<i64, RolloutError> {
        let rollout = self.open_in(RolloutState::Active, "no_active_rollout").await?;
        self.store
            .set_rollout_state(rollout.id, RolloutState::Halted, self.timer.now_ms(), Some("halted by the operator"))
            .await
            .map_err(|error| store_error(&error))?;
        tracing::warn!(rollout = rollout.id, "the operator halted the rollout");
        Ok(rollout.id)
    }

    /// `router upgrade resume`: the halted rollout is `active` again. The caller then runs
    /// [`Rollouts::run_until_idle`] on its own task; an org that did not pass stays as it is.
    ///
    /// # Errors
    ///
    /// `no_halted_rollout`; a failure of the store.
    pub async fn resume(&self) -> Result<i64, RolloutError> {
        let rollout = self.open_in(RolloutState::Halted, "no_halted_rollout").await?;
        self.store
            .set_rollout_state(rollout.id, RolloutState::Active, self.timer.now_ms(), Some("resumed by the operator"))
            .await
            .map_err(|error| store_error(&error))?;
        tracing::info!(rollout = rollout.id, "the operator resumed the rollout");
        Ok(rollout.id)
    }

    /// The open rollout when it has the state `state`, else the error `code`.
    async fn open_in(&self, state: RolloutState, code: &'static str) -> Result<RolloutRow, RolloutError> {
        match self.store.open_rollout().await.map_err(|error| store_error(&error))? {
            Some(rollout) if rollout.state == state => Ok(rollout),
            _ => Err(RolloutError::new(code, 409, format!("no rollout is {}", state.as_str()))),
        }
    }

    /// `router upgrade revert <slug>` (ruling 30): the org goes back to the binary that it had at the start of its
    /// last rollout (`from_binary`): an open org moves, a closed org gets a pre-open copy.
    ///
    /// # Errors
    ///
    /// `unknown_org`; `not_in_rollout`; the [`MoveError`] of the step; a failure of the store.
    pub async fn revert(&self, slug: &str) -> Result<Value, RolloutError> {
        let Some(org) = self.store.org_by_slug(slug).await.map_err(|error| store_error(&error))? else {
            return Err(RolloutError::new("unknown_org", 404, format!("no org has the slug {slug}")));
        };
        let mut rollouts = self.store.rollouts().await.map_err(|error| store_error(&error))?;
        rollouts.sort_by_key(|rollout| std::cmp::Reverse(rollout.id));
        let mut found = None;
        for rollout in rollouts {
            let rows = self.store.rollout_orgs(rollout.id).await.map_err(|error| store_error(&error))?;
            if let Some(row) = rows.into_iter().find(|row| row.org == org.id) {
                found = Some((rollout, row));
                break;
            }
        }
        let Some((rollout, row)) = found else {
            return Err(RolloutError::new("not_in_rollout", 404, format!("the org {slug} is in no rollout")));
        };
        let back = row.from_binary.as_deref().and_then(BinaryHash::parse);
        let step = self
            .lifecycle
            .upgrade_org(slug, back, None)
            .await
            .map_err(|error| RolloutError::new(error.code(), error.status(), error.to_string()))?;
        let outcome = match step {
            UpgradeStep::Moved(outcome) => outcome.code(),
            UpgradeStep::Copied => "copied",
        };
        if matches!(step, UpgradeStep::Moved(MoveOutcome::Done) | UpgradeStep::Copied) {
            // A done rollout does not change: only the org went back.
            self.set_org(rollout.id, &org.id, RolloutOrgState::Reverted, Some("reverted by the operator")).await;
        }
        tracing::warn!(rollout = rollout.id, org = %slug, outcome, "the operator reverted an org of a rollout");
        Ok(json!({ "outcome": outcome, "rollout": rollout.id, "binary": row.from_binary }))
    }
}
