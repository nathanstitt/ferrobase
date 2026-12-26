//! The operations of the router on one org (plan 9-2, Task 9): the supervised package operations (ruling 20), the
//! purge (ruling 51), the restore at the start, and the hooks of the admin ops ([`OrgOps`]). The create of an org is
//! in `create.rs`.
//!
//! What a package operation can change in the data directory (B5, from `crates/ferrobase/src/operation/steps.rs` and
//! `live.rs`): `db/data.sqlite` and its WAL (the package rows, `_package_ops`, the migrations), `packages/sources/`,
//! `packages/ops/<id>/` (with `native/`), `backups/pre-migration/`, and `cache/`. A package's own migration can also
//! write each other database file of the directory. The list is not certain, so the copy of ruling 20 takes the whole
//! data directory: links are copied as links, sockets are left out (a socket is no data), and a special file stops the
//! copy. The copy has a bound, `builds.copyMaxMb` MiB of file data (default `builds.maxMb` × 4): above it the operation
//! refuses with `data_too_large` (409) and the org opens with no change. So a large org gets no package operation: a
//! copy-free operation (a snapshot or a rename of the data directory) is a later item of the plan.
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    os::{
        fd::OwnedFd,
        unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase_sync::time::Timer;
use nix::{
    fcntl::{OFlag, openat, readlinkat},
    sys::stat::Mode,
};
use serde_json::{Value, json};

use crate::{
    admin::{AdminError, AdminHooks, HookError, HookFuture, OpFuture, PackageCommand, PackageOp},
    binaries::BinaryHash,
    builds::{BuildError, Builds},
    cgroup::Limits,
    forms::{Hidden, SpawnForm, check_package},
    fsat::{self, Kind, MAX_DEPTH, ReadStats},
    lifecycle::{Lifecycle, OrgHold},
    org_files::OrgFiles,
    privileged::{Code, PrivError, Privileged},
    settings::RouterSettings,
    store::{OperationRow, OrgRow, Store},
    uids::{GiveTarget, Owner},
};

/// The state of an operation that ended well.
pub const OPERATION_DONE: &str = "done";

/// The state of an operation that failed, and whose copy and old build came back.
pub const OPERATION_RESTORED: &str = "restored";

/// The state of an operation with no end whose command and build ended well (M1): a stop after it does not restore
/// the operation, and the next start ends it `done`.
pub const OPERATION_BUILT: &str = "built";

/// The state of an operation with no end whose restore runs or failed (I1): the next start restores it again.
pub const OPERATION_RESTORING: &str = "restoring";

/// The most `FERROBASE_*` names of the env of a package command (the check of the helper, ruling 38).
const MAX_PACKAGE_ENV: usize = 32;

/// What the operations of the router share.
pub(crate) struct OpsInner {
    pub(crate) lifecycle: Lifecycle,
    pub(crate) store: Store,
    pub(crate) builds: Builds,
    pub(crate) privileged: Arc<Privileged>,
    pub(crate) settings: Arc<RouterSettings>,
    pub(crate) timer: Arc<dyn Timer>,
    /// The test seams of G1 and G7. SECURITY: this field must never exist in a release build (it can give out the
    /// password of a first superuser); only the feature `test-support` makes it.
    #[cfg(feature = "test-support")]
    pub(crate) seams: OpsSeams,
}

/// The test seams of the operations: a tap of the password of each first superuser (so that G1 can search for it in
/// each log), a failure of the next open of a package operation (G7), a failure of the next restore (G14), and the
/// gates in the copy and before the open (the G6 twins). SECURITY: this type must never exist in a release build; only
/// the feature `test-support` makes it.
#[cfg(feature = "test-support")]
#[derive(Default)]
pub(crate) struct OpsSeams {
    passwords: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
    fail_open: std::sync::atomic::AtomicBool,
    fail_restore: std::sync::atomic::AtomicBool,
    copy_gate: std::sync::Mutex<Option<GateEnds>>,
    open_gate: std::sync::Mutex<Option<GateEnds>>,
}

/// The ends of a gate that the step holds: it says that it came, then it waits for the release.
#[cfg(feature = "test-support")]
type GateEnds = (tokio::sync::oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

/// A gate of a test in a package operation (the G6 twins): `reached` gets a value when the operation comes to the
/// step, and the step waits until `release` sends. When `release` drops, the step does not go on, as at a stop of the
/// router. SECURITY: this type must never exist in a release build; only the feature `test-support` makes it.
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct StepGate {
    /// Gets a value when the operation comes to the step.
    pub reached: tokio::sync::oneshot::Receiver<()>,
    /// Lets the step go on.
    pub release: std::sync::mpsc::Sender<()>,
}

/// A new gate: the test keeps the [`StepGate`], and the step gets the ends.
#[cfg(feature = "test-support")]
fn new_gate() -> (StepGate, GateEnds) {
    let (reached_tx, reached) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    (StepGate { reached, release }, (reached_tx, release_rx))
}

/// SECURITY: these seams must never exist in a release build; only the feature `test-support` makes them.
#[cfg(feature = "test-support")]
impl OpsInner {
    /// Gives `password` to the tap of a test (a test seam of G1).
    pub(crate) fn tap_password(&self, password: &str) {
        if let Some(tap) = self.seams.passwords.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            let _ = tap.send(password.to_string());
        }
    }

    /// True once after [`OrgOps::fail_next_open`] (a test seam of G7).
    fn open_fails(&self) -> bool {
        self.seams.fail_open.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// True once after [`OrgOps::fail_next_restore`] (a test seam of G14).
    fn restore_fails(&self) -> bool {
        self.seams.fail_restore.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// The step of the copy gate of [`OrgOps::gate_copy`], once: it runs after the first file of the copy.
    fn copy_step(&self) -> impl FnMut() -> io::Result<()> + Send + 'static {
        let mut ends = self.seams.copy_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        move || {
            let Some((reached, release)) = ends.take() else { return Ok(()) };
            let _ = reached.send(());
            release.recv().map_err(|_| io::Error::other("a test stopped the copy"))
        }
    }

    /// The open gate of [`OrgOps::gate_open`]: it waits for its release, or forever when the release drops (a stop).
    async fn open_step(&self) {
        let ends = self.seams.open_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let Some((reached, release)) = ends else { return };
        let _ = reached.send(());
        if !matches!(ferrobase_spawn::spawn_blocking(move || release.recv()).await, Ok(Ok(()))) {
            std::future::pending::<()>().await;
        }
    }
}

/// The operations of the router on its orgs, and the hooks of the admin ops. A clone shares them.
#[derive(Clone)]
pub struct OrgOps {
    pub(crate) inner: Arc<OpsInner>,
}

impl std::fmt::Debug for OrgOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgOps").finish_non_exhaustive()
    }
}

impl OrgOps {
    /// The operations over the parts of a router.
    #[must_use]
    pub fn new(
        lifecycle: Lifecycle,
        store: Store,
        builds: Builds,
        privileged: Arc<Privileged>,
        settings: Arc<RouterSettings>,
        timer: Arc<dyn Timer>,
    ) -> OrgOps {
        OrgOps {
            inner: Arc::new(OpsInner {
                lifecycle,
                store,
                builds,
                privileged,
                settings,
                timer,
                #[cfg(feature = "test-support")]
                seams: OpsSeams::default(),
            }),
        }
    }

    /// Sends the password of each first superuser that a create makes to `tap` (a test seam of G1: the test searches
    /// each log for it). SECURITY: it must never exist in a release build; only the feature `test-support` makes it.
    #[cfg(feature = "test-support")]
    pub fn tap_passwords(&self, tap: tokio::sync::mpsc::UnboundedSender<String>) {
        *self.inner.seams.passwords.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tap);
    }

    /// Makes the open after the next package command and build fail once (a test seam of G7). SECURITY: it must never
    /// exist in a release build; only the feature `test-support` makes it.
    #[cfg(feature = "test-support")]
    pub fn fail_next_open(&self) {
        self.inner.seams.fail_open.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes the next restore of a package operation fail once (a test seam of G14). SECURITY: it must never exist in
    /// a release build; only the feature `test-support` makes it.
    #[cfg(feature = "test-support")]
    pub fn fail_next_restore(&self) {
        self.inner.seams.fail_restore.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// A gate after the first file of the next copy of a data directory (a test seam of a G6 twin). SECURITY: it must
    /// never exist in a release build; only the feature `test-support` makes it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn gate_copy(&self) -> StepGate {
        let (gate, ends) = new_gate();
        *self.inner.seams.copy_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ends);
        gate
    }

    /// A gate before the open of the next package operation, after its good build (a test seam of a G6 twin).
    /// SECURITY: it must never exist in a release build; only the feature `test-support` makes it.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn gate_open(&self) -> StepGate {
        let (gate, ends) = new_gate();
        *self.inner.seams.open_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ends);
        gate
    }

    /// The work of the start (rulings 20 and 51): each package operation with no end is restored (its copy and its
    /// old build; the org opens at its next request), and each purge that a stop cut ends. A failure has one `error`
    /// line, and the next start tries again.
    pub async fn resume(&self, purges: &[String]) {
        let operations = match self.inner.store.open_operations().await {
            Ok(operations) => operations,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the operations with no end; none is restored");
                Vec::new()
            }
        };
        let orgs = match self.inner.store.orgs().await {
            Ok(orgs) => orgs,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the orgs; no operation with no end is restored, and each org of one stays closed");
                Vec::new()
            }
        };
        for operation in operations {
            let Some(row) = orgs.iter().find(|row| row.id == operation.org) else {
                tracing::error!(operation = operation.id, "an operation with no end names no org that the store gave; it stays");
                continue;
            };
            self.resume_one(row, &operation).await;
        }
        // The snapshots of the moves whose time is over (9-3 ruling 24), after the cut moves ended.
        self.inner.lifecycle.sweep_snapshots().await;
        for slug in purges {
            let row = match self.inner.store.org_by_slug(slug).await {
                Ok(Some(row)) => row,
                Ok(None) => continue,
                Err(error) => {
                    tracing::error!(org = %slug, error = %error, "the store cannot read an org whose purge a stop cut");
                    continue;
                }
            };
            match purge(Arc::clone(&self.inner), row).await {
                Ok(()) => tracing::info!(org = %slug, "a purge that a stop cut ended"),
                Err(error) => {
                    tracing::error!(org = %slug, error = %error, "a purge that a stop cut cannot end; the next start tries again");
                }
            }
        }
    }
}

impl OrgOps {
    /// The end of the operation `operation` of `row` that a stop cut (rulings 20, C1 and M1). With no complete copy the
    /// command did not start, so the data is as it was: it ends `restored` with no restore. A `built` operation has its
    /// new data and its new build: it ends `done`. Else the copy and the old build come back. A failure has one `error`
    /// line, the operation stays open (the org does not open), and the next start tries again.
    async fn resume_one(&self, row: &OrgRow, operation: &OperationRow) {
        let inner = &self.inner;
        // A move has its own end (9-3 checklist 23): a restore of its snapshot, or none.
        if operation.kind == crate::lifecycle::MOVE_KIND {
            inner.lifecycle.resolve_move(&row.slug, operation).await;
            return;
        }
        // A pre-open copy of a rollout (9-3 checklist 24): the org did not get its new binary; its copy goes.
        if operation.kind == crate::lifecycle::UPGRADE_COPY_KIND {
            inner.lifecycle.resolve_upgrade_copy(&row.slug, operation).await;
            return;
        }
        let (root, id) = (&inner.settings.root, operation.id);
        let end = |state: &'static str, note: &'static str| async move {
            let detail = json!({ "error": note }).to_string();
            match inner.store.end_operation(id, state, inner.timer.now_ms(), Some(&detail)).await {
                Ok(()) => {
                    remove_copy(root, &row.slug, id).await;
                    true
                }
                Err(error) => {
                    tracing::error!(org = %row.slug, operation = id, error = %error, "the end of an operation that a stop cut cannot be written; the next start tries again");
                    false
                }
            }
        };
        if operation.state == OPERATION_BUILT {
            if end(OPERATION_DONE, "the router stopped after the build; the org opens with its new build").await {
                tracing::warn!(org = %row.slug, operation = id, "an operation that a stop cut after its build ended with its new build");
            }
            return;
        }
        let copy = pre_op_dir(root, &row.slug, id);
        let complete = ferrobase_spawn::spawn_blocking(move || std::fs::symlink_metadata(copy).map(|meta| meta.is_dir())).await;
        match complete {
            Ok(Ok(true)) => {}
            Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => {
                if end(OPERATION_RESTORED, "the router stopped before the copy was complete; the data did not change").await {
                    tracing::warn!(org = %row.slug, operation = id, "an operation that a stop cut before its command ended with no change");
                }
                return;
            }
            other => {
                tracing::error!(org = %row.slug, operation = id, result = ?other, "the copy of an operation that a stop cut cannot be read; it stays open, and the next start tries again");
                return;
            }
        }
        let old = OldBuild::parse(operation.detail.as_deref());
        let hold = inner.lifecycle.hold(&row.slug).await;
        match restore(inner, &hold, row, &old, id).await {
            Ok(()) => {
                if end(OPERATION_RESTORED, "the router stopped during the operation").await {
                    tracing::warn!(org = %row.slug, operation = id, "an operation that a stop cut was restored");
                }
            }
            Err(error) => {
                tracing::error!(org = %row.slug, operation = id, error = %error.message, "an operation that a stop cut cannot be restored; the org stays closed, and the next start tries again");
            }
        }
    }
}

impl AdminHooks for OrgOps {
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.inner.lifecycle.on_suspend(org)
    }

    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.inner.lifecycle.on_delete(org)
    }

    fn on_purge<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        let (inner, org) = (Arc::clone(&self.inner), org.clone());
        // On its own task: a caller that goes away does not stop the delete half way.
        let task = ferrobase_spawn::spawn(purge(inner, org));
        Box::pin(async move { task.await.map_err(|error| HookError(format!("the purge stopped: {error}")))? })
    }

    fn on_retry_restore<'a>(&'a self, org: &'a OrgRow, operation: &'a OperationRow) -> HookFuture<'a> {
        Box::pin(async move {
            // The restore has its own lines; a failure keeps the operation open for the next try.
            self.resume_one(org, operation).await;
            Ok(())
        })
    }

    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        self.inner.lifecycle.on_plan_now(org)
    }

    fn on_create<'a>(&'a self, org: &'a OrgRow, owner_email: &'a str) -> OpFuture<'a> {
        let (inner, org, email) = (Arc::clone(&self.inner), org.clone(), owner_email.to_string());
        let task = ferrobase_spawn::spawn(crate::create::create(inner, org, email));
        Box::pin(async move { task.await.map_err(|error| stopped(&error))? })
    }

    fn on_package<'a>(&'a self, org: &'a OrgRow, op: &'a PackageOp) -> OpFuture<'a> {
        let (inner, org, op) = (Arc::clone(&self.inner), org.clone(), op.clone());
        let task = ferrobase_spawn::spawn(package(inner, org, op));
        Box::pin(async move { task.await.map_err(|error| stopped(&error))? })
    }

    fn on_org_move<'a>(&'a self, org: &'a OrgRow, shard: Option<&'a str>) -> OpFuture<'a> {
        self.inner.lifecycle.on_org_move(org, shard)
    }

    fn on_shard_drain<'a>(&'a self, name: &'a str) -> OpFuture<'a> {
        self.inner.lifecycle.on_shard_drain(name)
    }

    fn on_shard_list(&self) -> OpFuture<'_> {
        let shards = serde_json::to_value(self.inner.lifecycle.shard_list())
            .map(|shards| json!({ "shards": shards }))
            .map_err(|error| AdminError::new("internal", 500, format!("the list of the shards cannot be written: {error}")));
        Box::pin(std::future::ready(shards))
    }
}

/// The error of an op whose task stopped (the router stops).
fn stopped(error: &tokio::task::JoinError) -> AdminError {
    AdminError::new("stopped", 503, format!("the operation stopped: {error}"))
}

/// The build of an org before an operation: the restore names it again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OldBuild {
    key: Option<String>,
    hash: Option<String>,
}

impl OldBuild {
    /// The build of `row`.
    fn of(row: &OrgRow) -> OldBuild {
        OldBuild { key: row.build_key.clone(), hash: row.inputs_hash.clone() }
    }

    /// The note of the start of an operation.
    fn detail(&self) -> String {
        json!({ "build": self.key, "hash": self.hash }).to_string()
    }

    /// The build of the note `detail`.
    fn parse(detail: Option<&str>) -> OldBuild {
        let value: Value = detail.and_then(|detail| ferrobase_json::from_str(detail).ok()).unwrap_or(Value::Null);
        let text = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_string);
        OldBuild { key: text("build"), hash: text("hash") }
    }
}

/// The name of the command, for the row of the operation.
fn command_name(command: &PackageCommand) -> &'static str {
    match command {
        PackageCommand::Install => "install",
        PackageCommand::Upgrade => "upgrade",
        PackageCommand::Downgrade => "downgrade",
        PackageCommand::Uninstall => "uninstall",
        PackageCommand::Grant => "grant",
        PackageCommand::Revoke => "revoke",
    }
}

/// The directory of the copy of the operation `id` of `slug`: `<root>/control/deploy/<slug>/pre-op-<id>/` (ruling 53).
#[must_use]
pub fn pre_op_dir(root: &Path, slug: &str, id: i64) -> PathBuf {
    root.join("control").join("deploy").join(slug).join(format!("pre-op-{id}"))
}

/// The data directory of `slug`.
fn data_dir(root: &Path, slug: &str) -> PathBuf {
    root.join("orgs").join(slug).join("data")
}

/// A local path as a spec is made canonical, and is refused when it is inside `<root>` (ruling 20); a spec that is
/// not a path stays as it is.
fn canonical_specs(specs: &[String], root: &Path) -> Result<Vec<String>, AdminError> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    specs
        .iter()
        .map(|spec| {
            if !spec.starts_with('/') && !spec.starts_with('.') {
                return Ok(spec.clone());
            }
            let bad = || AdminError::new("bad_path", 400, "a path as a spec must be absolute, must exist, and must be outside the root");
            if !spec.starts_with('/') {
                return Err(bad());
            }
            let canonical = std::fs::canonicalize(spec).map_err(|_| bad())?;
            if canonical.starts_with(&root) {
                return Err(bad());
            }
            canonical.to_str().map(str::to_string).ok_or_else(bad)
        })
        .collect()
}

/// The `FERROBASE_*` env of a package command (ruling 20): each `packages.*` key of the org's `set` and each
/// `FERROBASE_PACKAGES_*` line of its `operator.env`, the same sources as the open of the org.
fn package_env(row: &OrgRow, settings: &RouterSettings) -> Result<BTreeMap<String, Hidden>, AdminError> {
    let plan = settings
        .plans
        .get(&row.plan)
        .ok_or_else(|| AdminError::new("unknown_plan", 400, format!("router.toml has no plan {}", row.plan)))?;
    let contents = OrgFiles::contents(row, plan, settings).map_err(|error| AdminError::new("org_files", 500, error.to_string()))?;
    let mut env = BTreeMap::new();
    for (key, value) in contents.set.iter().filter(|(key, _)| key.starts_with("packages.")) {
        env.insert(ferrobase_config::Registry::env_name(key), Hidden(value.clone()));
    }
    for (name, value) in contents.env.lines().filter_map(|line| line.split_once('=')) {
        if name.starts_with("FERROBASE_PACKAGES_") {
            env.insert(name.to_string(), Hidden(value.to_string()));
        }
    }
    if env.len() > MAX_PACKAGE_ENV {
        return Err(AdminError::new("bad_env", 400, format!("the org gives more than {MAX_PACKAGE_ENV} packages values")));
    }
    Ok(env)
}

/// The admin error of a refusal of the form `error` (a check of the router or of the helper).
fn refused(error: &PrivError) -> AdminError {
    match error {
        PrivError::Code(Code::BadPath) => {
            AdminError::new("bad_path", 400, "a spec or the app is a path inside the root, or is not absolute")
        }
        PrivError::Code(Code::BadName) => {
            AdminError::new("bad_request", 400, "the command, a spec, a grant or a flag is not one of ruling 20")
        }
        other => AdminError::new("privileged", 500, other.to_string()),
    }
}

/// The package operation `op` of `org` (ruling 20). The org is offline for the operation.
async fn package(inner: Arc<OpsInner>, org: OrgRow, op: PackageOp) -> Result<Value, AdminError> {
    let settings = Arc::clone(&inner.settings);
    let root = settings.root.clone();
    let app_dir = settings
        .app_dirs
        .get(&org.app)
        .cloned()
        .ok_or_else(|| AdminError::new("unknown_app", 400, format!("router.toml has no app {}", org.app)))?;
    let (specs, env) = {
        let (specs, root, row, settings) = (op.specs.clone(), root.clone(), org.clone(), Arc::clone(&settings));
        ferrobase_spawn::spawn_blocking(move || Ok::<_, AdminError>((canonical_specs(&specs, &root)?, package_env(&row, &settings)?)))
            .await
            .map_err(|error| stopped(&error))??
    };
    let form = SpawnForm::Package {
        slug: org.slug.clone(),
        slot: None,
        app: app_dir.clone(),
        command: op.command,
        specs,
        grants: op.grants.clone(),
        grant_all: op.grant_all,
        dry_run: op.dry_run,
        allow_data_loss: op.allow_data_loss,
        files_gone: op.files_gone,
        env,
        limits: None,
        // The package job runs the binary of the org (9-3 ruling 29).
        binary: org.binary.as_deref().and_then(BinaryHash::parse),
    };
    // The router's own check of the form, with the limits that the run gives it (G8); the helper checks it again.
    let mut probe = form.clone();
    if let SpawnForm::Package { limits, .. } = &mut probe {
        *limits = settings.shards.cgroup_root.as_ref().and_then(|_| Limits::of_builds(&settings.builds));
    }
    check_package(&probe, &root).map_err(|error| refused(&error))?;

    let hold = inner.lifecycle.hold(&org.slug).await;
    hold.close().await.map_err(|error| AdminError::new("unavailable", 503, format!("the org cannot close: {error}")))?;
    let row = inner.store.org_by_slug(&org.slug).await?.ok_or_else(|| AdminError::new("unknown_org", 404, "the org has no row"))?;
    // B1: an operation whose restore failed holds data that was not restored. A copy of that data, and its open, would
    // let a later restore put the old copy over new writes.
    if inner.store.has_open_operation(&row.id).await? {
        return Err(AdminError::new(
            "operation_open",
            409,
            "an operation of the org has no end (its restore failed); the org stays closed until a restore ends",
        ));
    }
    let old = OldBuild::of(&row);
    let id = inner.store.start_operation_with(&row.id, command_name(&op.command), inner.timer.now_ms(), &old.detail()).await?;
    let copied = {
        let (data, copy, bound) = (data_dir(&root, &row.slug), pre_op_dir(&root, &row.slug, id), copy_bound(&settings));
        // SECURITY: a test seam; it must never exist in a release build.
        #[cfg(feature = "test-support")]
        let mut step = inner.copy_step();
        #[cfg(not(feature = "test-support"))]
        let mut step = || -> io::Result<()> { Ok(()) };
        ferrobase_spawn::spawn_blocking(move || copy_data_with(&data, &copy, bound, None, &mut step))
            .await
            .map_err(|error| io::Error::other(error.to_string()))
    };
    if let Err(error) = copied.and_then(|copied| copied) {
        let too_large = error.kind() == io::ErrorKind::FileTooLarge;
        let code = if too_large { "data_too_large" } else { "copy_failed" };
        tracing::error!(org = %row.slug, operation = id, error = %error, "the copy of the data directory before an operation failed; the operation does not run");
        let detail = json!({ "error": code }).to_string();
        // An end that is not written keeps the org closed: the next start ends the operation with no change.
        match inner.store.end_operation(id, OPERATION_RESTORED, inner.timer.now_ms(), Some(&detail)).await {
            Ok(()) => {
                remove_copy(&root, &row.slug, id).await;
                if let Err(error) = hold.open().await {
                    tracing::warn!(org = %row.slug, error = %error, "the org does not open after a refused copy; a request opens it");
                }
            }
            Err(error) => {
                tracing::error!(org = %row.slug, operation = id, error = %error, "the end of an operation with no copy cannot be written; the org stays closed until the next start");
            }
        }
        if too_large {
            let mib = settings.builds.copy_max_mb;
            return Err(AdminError::new(
                code,
                409,
                format!(
                    "the data directory holds more than {mib} MiB (builds.copyMaxMb), the bound of the copy before an operation; the operation does not run and the org opens with no change"
                ),
            ));
        }
        return Err(AdminError::new(code, 500, "the copy of the data directory failed; the org opens with no change"));
    }
    let ran = run_steps(&inner, &hold, &row, &app_dir, form, id).await;
    let Err((step, code)) = ran else {
        // An end that is not written leaves the operation `built`: the next start ends it `done`.
        if let Err(error) = inner.store.end_operation(id, OPERATION_DONE, inner.timer.now_ms(), None).await {
            tracing::error!(
                org = %row.slug,
                operation = id,
                error = %error,
                "the end of a package operation cannot be written; the org runs now, but it will not open after its next park until the router starts again"
            );
            return Err(error.into());
        }
        remove_copy(&root, &row.slug, id).await;
        tracing::info!(org = %row.slug, operation = id, "a package operation ended");
        return Ok(json!({ "id": id, "state": OPERATION_DONE }));
    };
    tracing::warn!(org = %row.slug, operation = id, step, code = %code, "a package operation failed; the router restores the org");
    // A `built` operation is not restored at the next start: the restore marks it first.
    if let Err(error) = inner.store.set_operation_state(id, OPERATION_RESTORING).await {
        tracing::error!(org = %row.slug, operation = id, error = %error, "the state of a failed operation cannot be written; the org stays closed until the next start");
        return Err(AdminError::new(
            "operation_failed",
            500,
            format!("the {step} failed ({code}); the org stays closed until the next start"),
        ));
    }
    if let Err(error) = restore(&inner, &hold, &row, &old, id).await {
        // I1: the operation stays open with its copy, and the org does not open until a restore ends.
        tracing::error!(org = %row.slug, operation = id, error = %error.message, "the restore of a failed package operation failed; the operation stays open, the org stays closed, and the next start restores it again");
        return Err(AdminError::new(
            "operation_failed",
            500,
            format!("the {step} failed ({code}); the restore failed; the org stays closed until the next start restores it"),
        ));
    }
    let detail = json!({ "step": step, "code": code }).to_string();
    inner.store.end_operation(id, OPERATION_RESTORED, inner.timer.now_ms(), Some(&detail)).await?;
    remove_copy(&root, &row.slug, id).await;
    let open_note = match hold.open().await {
        Ok(_) => "the org is open with its old build",
        Err(error) => {
            tracing::warn!(org = %row.slug, operation = id, error = %error, "the org does not open after the restore; a request opens it");
            "the org did not open; a request opens it"
        }
    };
    Err(AdminError::new(
        "operation_failed",
        500,
        format!("the {step} failed ({code}); the data directory and the build of the org were restored; {open_note}"),
    ))
}

/// The steps of a package operation `id` after the copy: the command, the build, the state `built` (M1) and the open.
/// Gives the failed step and its code.
async fn run_steps(
    inner: &OpsInner,
    hold: &OrgHold,
    row: &OrgRow,
    app_dir: &Path,
    form: SpawnForm,
    id: i64,
) -> Result<(), (&'static str, String)> {
    let failed = |step: &'static str, error: &BuildError| {
        tracing::warn!(org = %row.slug, step, code = error.code(), error = %error, "a step of a package operation failed");
        (step, error.code().to_string())
    };
    inner.builds.run_package(&row.slug, form).await.map_err(|error| failed("command", &error))?;
    let fresh = match inner.store.org_by_slug(&row.slug).await {
        Ok(Some(fresh)) => fresh,
        Ok(None) => return Err(("build", "no_org".to_string())),
        Err(error) => {
            tracing::warn!(org = %row.slug, error = %error, "the store cannot read the org for its build");
            return Err(("build", "store".to_string()));
        }
    };
    inner.builds.build_for(&fresh, app_dir).await.map_err(|error| failed("build", &error))?;
    inner.store.set_operation_state(id, OPERATION_BUILT).await.map_err(|error| {
        tracing::warn!(org = %row.slug, error = %error, "the state built of an operation cannot be written");
        ("build", "store".to_string())
    })?;
    // SECURITY: a test seam; it must never exist in a release build.
    #[cfg(feature = "test-support")]
    {
        inner.open_step().await;
        if inner.open_fails() {
            return Err(("open", "open_failed".to_string()));
        }
    }
    hold.open_in_operation().await.map(drop).map_err(|error| {
        tracing::warn!(org = %row.slug, error = %error, "the open after a package operation failed");
        ("open", "open_failed".to_string())
    })
}

/// Restores the org of `row` from the copy of the operation `id`: its directory goes to the router's uid (a stop can
/// have left it with a slot), the data directory gets the copy back, and the old build is named again (or built again
/// from the restored data when the sweep deleted it). The caller holds the org.
async fn restore(inner: &OpsInner, hold: &OrgHold, row: &OrgRow, old: &OldBuild, id: i64) -> Result<(), AdminError> {
    let root = inner.settings.root.clone();
    let fail = |what: &str, error: &dyn std::fmt::Display| AdminError::new("restore_failed", 500, format!("{what}: {error}"));
    hold.close().await.map_err(|error| fail("the close", &error))?;
    if root.join("orgs").join(&row.slug).exists() {
        inner.privileged.give(GiveTarget::Org(row.slug.clone()), Owner::Router).await.map_err(|error| fail("the give back", &error))?;
    }
    // SECURITY: a test seam; it must never exist in a release build.
    #[cfg(feature = "test-support")]
    if inner.restore_fails() {
        return Err(fail("the restore", &"a test fault"));
    }
    let (data, copy) = (data_dir(&root, &row.slug), pre_op_dir(&root, &row.slug, id));
    ferrobase_spawn::spawn_blocking(move || restore_data(&data, &copy))
        .await
        .map_err(|error| fail("the restore", &error))?
        .map_err(|error| fail("the restore of the copy", &error))?;
    let named = match (&old.key, &old.hash) {
        (Some(key), Some(hash)) => inner.builds.restore_build(&row.slug, key, hash).await.map_err(|error| fail("the old build", &error))?,
        _ => true,
    };
    if !named {
        let app_dir = inner.settings.app_dirs.get(&row.app).cloned().ok_or_else(|| fail("the app", &row.app))?;
        let fresh = inner.store.org_by_slug(&row.slug).await?.ok_or_else(|| fail("the row", &row.slug))?;
        inner
            .builds
            .build_for(&fresh, &app_dir)
            .await
            .map_err(|error: BuildError| fail("the build of the restored data", &error.code()))?;
    }
    Ok(())
}

/// Removes the copy of the operation `id`, complete or not. A failure has one `warn` line.
async fn remove_copy(root: &Path, slug: &str, id: i64) {
    let (root, slug) = (root.to_path_buf(), slug.to_string());
    let removed = ferrobase_spawn::spawn_blocking(move || -> io::Result<()> {
        let deploy = open_dir_path(&root.join("control").join("deploy").join(&slug))?;
        let name = std::ffi::OsString::from(format!("pre-op-{id}"));
        fsat::remove_tree(&deploy, &part_of(&name))?;
        fsat::remove_tree(&deploy, &name)
    })
    .await;
    let error = match removed {
        Ok(Ok(())) => return,
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(operation = id, error = %error, "the copy of an operation cannot be removed");
}

/// The purge of an archived org (ruling 51): the org closes, its directory goes to the router's uid, the directory and
/// the copies of its operations and its env file `control/orgs/<slug>.env` (R-9-4) are deleted with no follow of a
/// link, and the row is marked purged.
async fn purge(inner: Arc<OpsInner>, org: OrgRow) -> Result<(), HookError> {
    let hold = inner.lifecycle.hold(&org.slug).await;
    hold.close().await.map_err(|error| HookError(format!("the org cannot close: {error}")))?;
    let root = inner.settings.root.clone();
    if root.join("orgs").join(&org.slug).exists() {
        inner
            .privileged
            .give(GiveTarget::Org(org.slug.clone()), Owner::Router)
            .await
            .map_err(|error| HookError(format!("the directory of the org cannot be given back: {error}")))?;
    }
    let slug = org.slug.clone();
    ferrobase_spawn::spawn_blocking(move || -> io::Result<()> {
        let name = std::ffi::OsStr::new(&slug);
        fsat::remove_tree(&open_dir_path(&root.join("orgs"))?, name)?;
        let deploy = root.join("control").join("deploy");
        if deploy.exists() {
            fsat::remove_tree(&open_dir_path(&deploy)?, name)?;
        }
        // R-9-4: the env file of the org goes too, so that a new org of the slug does not get its values.
        let env = crate::org_files::org_env_source(&root, &slug);
        if let (Some(dir), Some(file)) = (env.parent().filter(|dir| dir.exists()), env.file_name()) {
            fsat::unlink_at(open_dir_path(dir)?, file)?;
        }
        Ok(())
    })
    .await
    .map_err(|error| HookError(format!("the delete stopped: {error}")))?
    .map_err(|error| HookError(format!("the directory of the org cannot be deleted: {error}")))?;
    inner.store.set_purged(&org.slug, inner.timer.now_ms()).await.map_err(|error| HookError(error.to_string()))?;
    tracing::info!(org = %org.slug, "an org was purged");
    drop(hold);
    Ok(())
}

/// Opens the directory `path` with no follow of its last component.
fn open_dir_path(path: &Path) -> io::Result<OwnedFd> {
    nix::fcntl::open(path, OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC, Mode::empty())
        .map_err(fsat::io_error)
}

/// Makes the directory `path` (0700) when it is absent; a link or a file there is refused.
fn private_dir(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is not a directory", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            // The new entry is durable only after a sync of its parent (`control/` for `deploy/`).
            match path.parent() {
                Some(parent) => sync_dir(parent),
                None => Ok(()),
            }
        }
        Err(error) => Err(error),
    }
}

/// The bound of the copy before a package operation, in bytes: `builds.copyMaxMb` MiB (B5).
#[must_use]
pub fn copy_bound(settings: &RouterSettings) -> u64 {
    settings.builds.copy_max_mb.saturating_mul(1024 * 1024)
}

/// Copies the data directory `data` to the new directory `copy` (below `control/deploy/<slug>/`), with no follow of a
/// link. The sum of the copied file sizes is at most `max_bytes`. The copy goes into `<copy>.part`; each file and each
/// directory is synced, and only then the copy gets its name, and its parent is synced (C1).
///
/// # Errors
///
/// An error of the system; `InvalidData` for a special file or a tree deeper than [`MAX_DEPTH`]; `FileTooLarge` when
/// the files hold more than `max_bytes` (the part copy stays: the caller removes it).
pub fn copy_data(data: &Path, copy: &Path, max_bytes: u64) -> io::Result<()> {
    copy_data_with(data, copy, max_bytes, None, &mut || Ok(()))
}

/// [`copy_data`] with the counts of its directory reads in `stats`, which the test owns (a test seam of A8).
///
/// # Errors
///
/// As [`copy_data`].
#[cfg(feature = "test-support")]
pub fn copy_data_counted(data: &Path, copy: &Path, max_bytes: u64, stats: &ReadStats) -> io::Result<()> {
    copy_data_with(data, copy, max_bytes, Some(stats), &mut || Ok(()))
}

/// [`copy_data`] that runs `after_file` after each copied file (the gate of a test), with the counts of its directory
/// reads in `stats`.
fn copy_data_with(
    data: &Path,
    copy: &Path,
    max_bytes: u64,
    stats: Option<&ReadStats>,
    after_file: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let slug_dir = copy.parent().ok_or_else(|| io::Error::other("the copy has no parent"))?;
    let deploy = slug_dir.parent().ok_or_else(|| io::Error::other("the copy has no parent"))?;
    private_dir(deploy)?;
    private_dir(slug_dir)?;
    let name = copy.file_name().ok_or_else(|| io::Error::other("the copy has no name"))?;
    let part_name = part_of(name);
    let part = slug_dir.join(&part_name);
    // A copy that a stop cut goes first.
    let slug_fd = open_dir_path(slug_dir)?;
    fsat::remove_tree(&slug_fd, name)?;
    fsat::remove_tree(&slug_fd, &part_name)?;
    let source = open_dir_path(data)?;
    std::fs::create_dir(&part)?;
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o700))?;
    let mut budget = max_bytes;
    copy_tree(&source, &part, 0, &mut budget, stats, after_file)?;
    sync_dir(&part)?;
    // C1: the copy has its name only when each file and directory of it is on the disk, so a stop never leaves a part
    // copy under the name that the restore reads.
    std::fs::rename(&part, copy)?;
    sync_dir(slug_dir)?;
    sync_dir(deploy)
}

/// The suffix of a copy that is not complete.
const PART_SUFFIX: &str = ".part";

/// The name of the copy `name` while it is not complete: `<name>.part`.
fn part_of(name: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut part = name.to_os_string();
    part.push(PART_SUFFIX);
    part
}

/// Writes the entries of the directory `path` to the disk (fsync).
fn sync_dir(path: &Path) -> io::Result<()> {
    File::from(open_dir_path(path)?).sync_all()
}

/// Puts the copy `copy` back as the data directory `data`: the data directory is deleted with no follow of a link, and
/// the copy is copied in its place.
///
/// # Errors
///
/// As [`copy_data`].
pub fn restore_data(data: &Path, copy: &Path) -> io::Result<()> {
    let org = data.parent().ok_or_else(|| io::Error::other("the data directory has no parent"))?;
    let name = data.file_name().ok_or_else(|| io::Error::other("the data directory has no name"))?;
    let source = open_dir_path(copy)?;
    fsat::remove_tree(&open_dir_path(org)?, name)?;
    std::fs::create_dir(data)?;
    std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o700))?;
    // The copy was in its bound when it was made.
    let mut budget = u64::MAX;
    copy_tree(&source, data, 0, &mut budget, None, &mut || Ok(()))?;
    // The restore is durable before the operation ends `restored`: the entries of `data`, then `data` in `org`.
    sync_dir(data)?;
    sync_dir(org)
}

/// Copies each entry of the open directory `from` into the directory `to`, at the depth `depth`; `budget` is the count
/// of bytes that the copy can still write; `after_file` runs after each copied file; `stats` gets the counts of the
/// directory reads.
fn copy_tree(
    from: &OwnedFd,
    to: &Path,
    depth: usize,
    budget: &mut u64,
    stats: Option<&ReadStats>,
    after_file: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<()> {
    if depth >= MAX_DEPTH {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the tree is deeper than the copy goes"));
    }
    // Ruling 36 of plan 9-3: batches of at most LIST_BATCH names from one stream for each level.
    fsat::for_each_name(from, stats, |name| -> io::Result<()> {
        let os = fsat::os(&name);
        let Some(facts) = fsat::facts_at(from, os)? else { return Ok(()) };
        let target = to.join(os);
        match facts.kind {
            Kind::Dir => {
                let child = fsat::open_dir(from, os)?;
                std::fs::create_dir(&target)?;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))?;
                copy_tree(&child, &target, depth + 1, budget, stats, after_file)?;
                sync_dir(&target)?;
            }
            Kind::File => {
                let fd = openat(
                    from,
                    name.as_c_str(),
                    OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
                    Mode::empty(),
                )
                .map_err(fsat::io_error)?;
                if fsat::facts_of(&fd)?.kind != Kind::File {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "a file changed its kind during the copy"));
                }
                let mut source = File::from(fd);
                let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(facts.mode & 0o700).open(&target)?;
                // One byte past the budget tells a file that is too large, also one that grows during the copy.
                let copied = io::copy(&mut io::Read::take(&mut source, budget.saturating_add(1)), &mut out)?;
                if copied > *budget {
                    return Err(io::Error::new(io::ErrorKind::FileTooLarge, "the data directory is larger than the bound of the copy"));
                }
                *budget -= copied;
                out.sync_all()?;
                after_file()?;
            }
            Kind::Link => {
                let points = readlinkat(from, name.as_c_str()).map_err(fsat::io_error)?;
                std::os::unix::fs::symlink(points, &target)?;
            }
            // A socket is no data (the control socket of the org): the next open makes it again.
            Kind::Socket => {}
            Kind::Special => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a special file: {}", fsat::text_of(&name))));
            }
        }
        Ok(())
    })
}
