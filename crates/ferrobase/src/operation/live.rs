//! The operation on a running `serve` (plan 4c, Task 12): the control ops `package.*` (ruling 25), the steps of a live
//! operation and the swap of the live generation under the hold of the writer (rulings 16, 17), the drain of the old pool
//! (ruling 30) and the stop of `serve` during an operation (ruling 51).
//!
//! The steps: (1) the plan, with the one-run mutex taken (ruling 2); (2) the record; (3) the build of the web files and
//! the server bundle into `<data>/packages/ops/<id>/`, and of the native bundles of `serve --native` into its `native/`
//! (Task 14); (4) the memory check, the load of the new pool, its services and the secret keys of the new set, the import
//! of the native bundles into the update store, then the stop of each uninstalled Rust package (ruling 7); (5) and (6)
//! one hold of the writer: the backup, the migration transaction, the release of the imported native updates and the
//! swap; (7) the load of the update service, the close of the sockets that are now stale, then the drain of the old pool.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ferrobase_auth::{Auth, AuthError};
use ferrobase_build::Platform;
use ferrobase_data::{
    Database, PackageName,
    files::Files,
    grants::Grants,
    package_ops::{OpRow, OpState},
};
use ferrobase_js::{Cron, Jobs, Pool};
use ferrobase_packages::{grants::GrantSpec, rust_package::RustPackages};
use ferrobase_sync::{protocol::ClientPlatform, server::Hub};
use serde_json::{Value, json};

#[cfg(feature = "test-support")]
use super::fault::{self, OpFault, TEST_GATE};
use super::npm;
use super::request::{Actor, Expected, OpKind, OpRefused, OpRequest, Spec, parse_grants};
use super::steps::{
    DirSettings, MemoryCheck, OPS_LIST_LIMIT, Planned, free_memory, hold_work, memory_check, plan_step, step_error, step_line, trim_after,
};
use crate::{
    backend::{self, Services},
    grants_command::{GrantChange, change as grants_change},
    live::{Generation, Live},
    mail_service::MailService,
    push_service::PushService,
    rust_runtime::DeclaredPath,
    rust_runtime::{Activity, PackageState, RustRunning},
    server_ops::{HOLDER_OPERATION, OneRun, OneRunGuard},
    static_files::Site,
};

/// The longest wait of the drain of an old pool (ruling 30).
const DRAIN_LIMIT: Duration = Duration::from_secs(30);

/// What the operations of one `serve` reach (a value of the start). The handles of the start are weak: the auth service
/// owns the ops, and a strong handle would keep the service, the hub and the database open after the stop.
pub(crate) struct OperationsParts {
    pub(crate) live: Weak<Live>,
    pub(crate) data: PathBuf,
    pub(crate) app_dir: PathBuf,
    /// The one-run mutex of `LiveSeed::one_run()` and its holder label (ruling 2).
    pub(crate) one_run: OneRun,
    pub(crate) hub: Weak<Hub>,
    pub(crate) site: Weak<Site>,
    pub(crate) database: Weak<Database>,
    pub(crate) auth: Weak<Auth>,
    pub(crate) files: Weak<Files>,
    pub(crate) mail: Weak<MailService>,
    pub(crate) push: Weak<PushService>,
    pub(crate) convert: Weak<ferrobase_convert::service::Convert>,
    /// The one thumbnail work of the instance: step 4 gives it to the pool of the new set.
    pub(crate) thumbs: Arc<crate::thumbs_http::ThumbWork>,
    pub(crate) jobs: Weak<Jobs>,
    /// The after runner: the drain of an old pool waits for its runs on that pool.
    pub(crate) after: Weak<Jobs>,
    pub(crate) cron: Option<Weak<Cron>>,
    pub(crate) rust: Weak<RustRunning>,
    /// The delivery of a server publish to the hub (it holds the hub weakly): step 4 gives it to the pool of the new set.
    pub(crate) channels: Arc<dyn ferrobase_js::channels::AppChannels>,
    pub(crate) yjs_triggers: crate::yjs_triggers::RustYjsTriggers,
    /// The settings of the start: the layers, the registry before the keys of the packages, auth, server code, files.
    pub(crate) dir: DirSettings,
    /// The Rust packages of the binary, as the start has them.
    pub(crate) rust_packages: RustPackages,
    pub(crate) source_maps: bool,
    /// `serve --prebuilt`: each operation is refused with `needs_app_source` (ruling 27).
    pub(crate) prebuilt: bool,
    /// An org of a shard: each operation is refused with `package_ops_supervised` (plan 9-1, ruling 2c).
    pub(crate) supervised: bool,
    /// The native side of `serve`: step 3 builds the bundles of its platforms, the hold releases them (Task 14).
    pub(crate) native: crate::NativeServe,
    /// The platforms of the `--prebuilt-native` directories, read at the start: an operation does not build them.
    pub(crate) prebuilt_platforms: Vec<Platform>,
    /// The update service of `serve`, which step 7 loads again after a release; none when `serve` serves no update.
    pub(crate) ota: Option<Arc<crate::ota::OtaService>>,
}

/// The package operations of one `serve`: the control ops, and the task of the operation that runs.
pub(crate) struct Operations {
    parts: OperationsParts,
    /// True from the stop of `serve` on (ruling 51).
    stop: tokio::sync::watch::Sender<bool>,
    /// The starts that are in their plan or their record (M1 of the review of Task 12): the stop waits for them.
    starting: tokio::sync::watch::Sender<usize>,
    /// The task of the operation that runs, or that ran last.
    task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Changes at the end of each operation task, after its last write and after the one-run mutex is free: `package.ops`
    /// with `wait` reads the row again. It holds the ids of the operations whose end was not written (at most
    /// `UNRECORDED_ENDS_MAX`), whose rows stay active: such a wait ends on the id.
    ends: tokio::sync::watch::Sender<BTreeSet<String>>,
}

/// The strong handles of one operation, taken at its start and held to its end.
struct Context {
    live: Arc<Live>,
    hub: Arc<Hub>,
    site: Arc<Site>,
    database: Arc<Database>,
    auth: Arc<Auth>,
    files: Arc<Files>,
    mail: Arc<MailService>,
    push: Arc<PushService>,
    convert: Arc<ferrobase_convert::service::Convert>,
    thumbs: Arc<crate::thumbs_http::ThumbWork>,
    jobs: Arc<Jobs>,
    after: Arc<Jobs>,
    cron: Option<Arc<Cron>>,
    rust: Arc<RustRunning>,
    channels: Arc<dyn ferrobase_js::channels::AppChannels>,
    yjs_triggers: crate::yjs_triggers::RustYjsTriggers,
}

/// What the task of one operation takes: steps 3 to 7 and the end of its row.
struct Task {
    context: Context,
    planned: Planned,
    id: String,
    request: OpRequest,
    dir: DirSettings,
    guard: RunGuard,
    native: NativePlan,
}

/// The one-run mutex of a live operation, and the trim of its npm work (rulings 17 and 18 of plan 4g). The drop trims the
/// store, the module tree and the links to the lock rows that the database holds, before the mutex goes: each end of the
/// operation after its plan (a refusal of the native plan, a stop, a record that fails, the end of the task, a panic of the
/// task) leaves only what the lockfile names, and no other run starts before the trim ended.
struct RunGuard {
    /// The app and the data directory of the trim; `None` with no npm work (or when the plan trimmed already).
    trim: Option<(PathBuf, PathBuf)>,
    _guard: OneRunGuard,
}

impl RunGuard {
    fn new(guard: OneRunGuard) -> RunGuard {
        RunGuard { trim: None, _guard: guard }
    }
}

impl Drop for RunGuard {
    // The fields drop after this body: the trim ends before the mutex goes.
    fn drop(&mut self) {
        if let Some((app_dir, data)) = self.trim.take() {
            trim_after(&app_dir, &data);
        }
    }
}

/// The arguments of `package.install|upgrade|downgrade|uninstall` (ruling 25).
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpArguments {
    specs: Vec<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    allow_data_loss: bool,
    #[serde(default)]
    files_gone: bool,
    #[serde(default)]
    skip_memory_check: bool,
    #[serde(default)]
    keep_prebuilt_native: bool,
    /// `--new-store-binary` (ruling 19 of plan 4e).
    #[serde(default)]
    new_store_binary: bool,
    /// Each `--grant` as the operator wrote it (ruling 11 of plan 4f).
    #[serde(default)]
    grants: Vec<String>,
    /// `--grant-all`.
    #[serde(default)]
    grant_all: bool,
}

/// What an operation does with the native bundles (Task 14): the platforms that step 3 builds for the new set, its
/// schema version (the define of each bundle), and the platforms of `--prebuilt-native` whose bundle the operation makes
/// stale (another schema version), which `--keep-prebuilt-native` accepted.
#[derive(Default)]
struct NativePlan {
    build: Vec<Platform>,
    schema_version: String,
    stale_prebuilt: Vec<Platform>,
    /// The update lines whose binaries lack a native module of the new set, which `--new-store-binary` accepted: step 7
    /// retires each (ruling 19 of plan 4e).
    retire: Vec<(Platform, String)>,
}

/// What the request says about the native side of the plan.
#[derive(Clone, Copy)]
struct NativeAsk {
    /// `--keep-prebuilt-native`.
    keep_prebuilt: bool,
    /// `--new-store-binary`.
    new_store_binary: bool,
    /// `--dry-run`: the plan shows each changed line and refuses nothing for it.
    dry_run: bool,
    /// The plan is of an operation request (not of a change of the base set at SIGHUP): only such a plan logs
    /// `native_check_skipped`.
    operation: bool,
}

impl NativeAsk {
    /// The native side of the operation request `request`.
    fn of(request: &OpRequest) -> NativeAsk {
        NativeAsk {
            keep_prebuilt: request.keep_prebuilt_native,
            new_store_binary: request.new_store_binary,
            dry_run: request.dry_run,
            operation: true,
        }
    }
}

/// One `info` line: the operation does not compare native modules (ruling 19 of plan 4e, spec risk 8).
pub(crate) fn native_check_skipped(why: &str) {
    tracing::info!(
        event = "native_check_skipped",
        "native_check_skipped: {why}, so the operation does not compare the native modules of the new set with the update lines; the next `serve --native` start builds and releases the bundles"
    );
}

/// The native modules that the packages of `app` need: the sorted union of their lists.
fn native_modules_of(app: &crate::app::App) -> Vec<String> {
    let modules: std::collections::BTreeSet<String> =
        app.client_packages().into_iter().flat_map(|package| package.native_modules).collect();
    modules.into_iter().collect()
}

/// The native check of step 1 (ruling 19 of plan 4e): for each platform of `platforms` (once each), each active line of
/// `channel` in the update store of `data`, with the modules of `new` that its binaries do not have. A line whose
/// fingerprint is the one that the app `app` gives a bundle of the line (ruling 19a: the binary is of this app's native
/// tree, which lists each module of the new set, as `native_module_missing` makes sure) lacks none. Any other line lacks
/// the modules that the `native.json` of its current release does not have. It reads files: the caller runs it on a
/// blocking thread.
///
/// The index is read leniently (final review of 4e, I2): a damaged release of a line of another channel or platform
/// does not stop the check. An active checked line whose current update does not verify is in the second list (its
/// platform, fingerprint and the reason): the check cannot know what its binaries have.
///
/// # Errors
/// `OpRefused` with the code of the store when its index cannot be read.
fn native_lines(
    app: &Path,
    data: &Path,
    channel: &crate::ota::Channel,
    platforms: &[Platform],
    new: &[String],
) -> Result<(Vec<ferrobase_packages::plan::NativeLine>, Vec<UnreadableLine>), OpRefused> {
    let store = crate::ota::Store::open(data);
    let refused = |error: &crate::ota::OtaError| {
        OpRefused::new(error.code(), format!("the native check of the operation cannot read the update store: {error}"))
    };
    store
        .read_index_lenient_with(|index, _damaged| Ok(checked_lines(app, &store, &index, channel, platforms, new)))
        .map_err(|error| refused(&error))
}

/// A line that the native check cannot judge: its current update does not verify.
struct UnreadableLine {
    platform: Platform,
    fingerprint: String,
    reason: String,
}

/// The refusal `native_line_unreadable` of the lines `lines` of `channel`: one detail for each line.
fn native_line_unreadable(ask: NativeAsk, channel: &crate::ota::Channel, lines: &[UnreadableLine]) -> OpRefused {
    let details: Vec<String> =
        lines.iter().map(|line| format!("{} {} {}: {}", channel.as_str(), line.platform, line.fingerprint, line.reason)).collect();
    let named: Vec<(String, String)> = lines.iter().map(|line| (line.platform.to_string(), line.fingerprint.clone())).collect();
    let mut refused = OpRefused::new(
        "native_line_unreadable",
        format!(
            "the current update of these update lines does not verify, so the check cannot know which native modules their binaries have: {}. Repair the update store, or {}",
            details.join("; "),
            native_go_on(ask, channel, &named)
        ),
    );
    refused.details = details;
    refused
}

/// The work of [`native_lines`] under the shared lock of the store.
fn checked_lines(
    app: &Path,
    store: &crate::ota::Store,
    index: &crate::ota::Index,
    channel: &crate::ota::Channel,
    platforms: &[Platform],
    new: &[String],
) -> (Vec<ferrobase_packages::plan::NativeLine>, Vec<UnreadableLine>) {
    let mut lines = Vec::new();
    let mut unreadable = Vec::new();
    let mut seen = Vec::new();
    for platform in platforms {
        if seen.contains(platform) {
            continue;
        }
        seen.push(*platform);
        let Some(found) = index.channels.get(channel.as_str()).and_then(|platforms| platforms.get(platform.as_str())) else {
            continue;
        };
        for (fingerprint, line) in found.iter().filter(|(_, line)| line.active) {
            let native = match store.verify_update(&line.current) {
                Ok((native, _)) => native,
                Err(error) => {
                    let reason = ferrobase_build::printable(&error.to_string());
                    unreadable.push(UnreadableLine { platform: *platform, fingerprint: fingerprint.clone(), reason });
                    continue;
                }
            };
            // A fingerprint that cannot be computed is no match: the line is judged by its release. The log says why, so
            // an operator who sees an unexpected `native_modules_changed` can find the cause.
            let own = match crate::ota::app_fingerprint(app, *platform, &native) {
                Ok(own) => own == *fingerprint,
                Err(error) => {
                    tracing::warn!(
                        %platform,
                        fingerprint = %fingerprint,
                        code = error.code(),
                        reason = %ferrobase_build::printable(&error.to_string()),
                        "native check: the fingerprint of this app's {platform} binary is not known, so the line {fingerprint} is judged by the native modules of its current release"
                    );
                    false
                }
            };
            let added = if own { Vec::new() } else { ferrobase_packages::native::added_native_modules(&native.native_modules, new) };
            lines.push(ferrobase_packages::plan::NativeLine {
                platform: platform.as_str().to_string(),
                fingerprint: fingerprint.clone(),
                added,
            });
        }
    }
    (lines, unreadable)
}

/// How an operator goes on past a refusal of the native check for the lines `lines` (platform, fingerprint) of
/// `channel`. An operation request takes `--new-store-binary`; a `SIGHUP` reload has no flag (final review of 4e, M1), so
/// its text names the operation and the `ota retire` command of each line.
fn native_go_on(ask: NativeAsk, channel: &crate::ota::Channel, lines: &[(String, String)]) -> String {
    if ask.operation {
        return "pass --new-store-binary to go on: the operation then retires these lines, and their binaries get 426 update_app"
            .to_string();
    }
    let retire: Vec<String> = lines
        .iter()
        .map(|(platform, fingerprint)| {
            format!("ferrobase ota retire --channel {} --platform {platform} --fingerprint {fingerprint}", channel.as_str())
        })
        .collect();
    format!(
        "a SIGHUP reload has no --new-store-binary: run the change as an operation with --new-store-binary, or retire these lines ({}) and send SIGHUP again",
        retire.join("; ")
    )
}

/// The refusal `native_modules_changed` of the lines `changed` of `channel` (ruling 19 of plan 4e): one detail for each
/// line, with its added modules.
fn native_modules_changed(ask: NativeAsk, channel: &crate::ota::Channel, changed: &[&ferrobase_packages::plan::NativeLine]) -> OpRefused {
    let details: Vec<String> = changed
        .iter()
        .map(|line| format!("{} {} {}: {}", channel.as_str(), line.platform, line.fingerprint, line.added.join(", ")))
        .collect();
    let lines: Vec<(String, String)> = changed.iter().map(|line| (line.platform.clone(), line.fingerprint.clone())).collect();
    let mut refused = OpRefused::new(
        "native_modules_changed",
        format!(
            "the packages of the new set need native modules that the binaries of these update lines do not have: {}. Build a new store binary with the modules; then {}",
            details.join("; "),
            native_go_on(ask, channel, &lines)
        ),
    );
    refused.details = details;
    refused
}

/// The release of the native bundle of one platform: its update id, or the code and the text of its failure.
type PlatformRelease = (Platform, Result<String, (String, String)>);

/// The sync platforms whose native release did not happen: their sockets stay open at the swap.
fn spared_platforms(releases: &[PlatformRelease]) -> Vec<ClientPlatform> {
    releases.iter().filter(|(_, release)| release.is_err()).filter_map(|(platform, _)| client_platform(*platform)).collect()
}

/// The sync platform of a native platform; none for a platform that sync does not name.
fn client_platform(platform: Platform) -> Option<ClientPlatform> {
    match platform {
        Platform::Ios => Some(ClientPlatform::Ios),
        Platform::Android => Some(ClientPlatform::Android),
        _ => None,
    }
}

/// The arguments of `package.ops`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpsArguments {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    wait: bool,
}

/// The arguments of `package.revoke` and `package.grant`: the text `<package>:<capability>`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GrantArguments {
    grant: String,
}

/// Why a grant change did not end: the rules refused it before any write, or a step failed.
enum GrantFailure {
    Refused(OpRefused),
    Failed(AuthError),
}

impl From<OpRefused> for GrantFailure {
    fn from(refused: OpRefused) -> GrantFailure {
        GrantFailure::Refused(refused)
    }
}

/// The blocking work of a grant change (ruling 28): the row is read, checked and written, the pool generation is swapped
/// with the server bundle that the pool serves and the new grant of the package, and the generation of `live` takes the
/// new row (ruling 27). When the swap fails the old grants are written back. The caller holds the one-run mutex.
fn grant_work(live: &Live, database: &Database, spec: &GrantSpec, kind: GrantChange) -> Result<Value, GrantFailure> {
    let failed = |error: &dyn std::fmt::Display| GrantFailure::Failed(AuthError::storage(error.to_string()));
    let read = |name: &str| -> Result<Option<ferrobase_data::PackageRow>, GrantFailure> {
        let rows = database.package_rows().map_err(|error| failed(&error))?;
        Ok(rows.into_iter().find(|row| row.name == name))
    };
    let old_row = read(&spec.package)?.ok_or_else(|| crate::grants_command::not_installed(&spec.package))?;
    // Each refusal of the rules comes before the write.
    let new = grants_change(&old_row, spec.capability, kind)?;
    let old = Grants::parse(&old_row.grants).map_err(|error| failed(&error))?;
    // The grant in force comes from the manifest that the app loaded (the directory), as `App::set_grants` has it, not from
    // the manifest of the stored row: after an edit of the directory and a reload they differ (M1 of the final review).
    let current = live.current();
    let effective = match current.inputs.app.effective_grants(&spec.package, &new) {
        Some(effective) => effective,
        None => crate::grants_command::effective_of_row(&old_row, &new).map_err(|error| failed(&format!("{error:#}")))?,
    };
    let package = PackageName::parse(&spec.package).map_err(|error| failed(&error))?;
    if !database.set_grants(&spec.package, &new).map_err(|error| failed(&error))? {
        return Err(crate::grants_command::not_installed(&spec.package).into());
    }
    // The pool is the owner of the code that serves: after a `SIGHUP` reload it is newer than `inputs.bundle`.
    let mut bundle = current.pool.current_bundle();
    bundle.grants.set(package, effective);
    #[cfg(feature = "test-support")]
    let swapped = if crate::test_hooks::grant_fault() == Some(crate::test_hooks::GrantFault::Swap) {
        Err("the swap failed (test fault)".to_string())
    } else {
        current.pool.swap(bundle.clone()).map_err(|error| error.to_string())
    };
    #[cfg(not(feature = "test-support"))]
    let swapped = current.pool.swap(bundle.clone()).map_err(|error| error.to_string());
    if let Err(cause) = swapped {
        let capability = spec.capability.name();
        tracing::error!(event = "grant_swap_failed", package = %spec.package, capability, %cause, "grant_swap_failed: the swap of the pool generation failed; the old grant is written back");
        match database.set_grants(&spec.package, &old) {
            Ok(true) => {}
            Ok(false) => {
                tracing::error!(event = "grant_record_differs", package = %spec.package, capability, "grant_record_differs: the row is gone, so the old grant was not written back");
            }
            Err(error) => {
                tracing::error!(event = "grant_record_differs", package = %spec.package, capability, %error, "grant_record_differs: the old grant could not be written back; the record differs from the grant in force");
            }
        }
        return Err(GrantFailure::Failed(AuthError::new(
            "grant_swap_failed",
            500,
            format!("the swap of the pool generation for {}:{capability} failed, so the grant is as it was: {cause}", spec.package),
        )));
    }
    // Nothing after the swap can fail: a later reload then cannot bring the old grant back. The row is the old one with the
    // new grants (the stored time of change is not read by any consumer of the generation).
    live.replace_grants(bundle, ferrobase_data::PackageRow { grants: new.to_json(), ..old_row }, &new);
    tracing::info!(event = "grant_changed", package = %spec.package, capability = spec.capability.name(), "grant_changed: the grant is in force for new calls");
    crate::grants_command::answer(spec, &new).map_err(|error| failed(&format!("{error:#}")))
}

/// The end of a step that did not go on: the end state of the row and its error.
type Ended = (OpState, Option<Value>);

fn stopping() -> AuthError {
    AuthError::new("unavailable_here", 503, "the server is stopping")
}

fn storage(error: impl std::fmt::Display) -> AuthError {
    AuthError::storage(error.to_string())
}

/// The request of the system path: an automatic upgrade or its way back. It has no `allowDataLoss` and no grant.
pub(crate) struct SystemRequest {
    /// The specs, as on the command line.
    pub(crate) specs: Vec<String>,
    /// The plan, and nothing written.
    pub(crate) dry_run: bool,
    /// [`OpRequest::keep_range`].
    pub(crate) keep_range: bool,
    /// [`OpRequest::expect_from`].
    pub(crate) expect_from: BTreeMap<String, Expected>,
}

fn supervised() -> AuthError {
    AuthError::new(
        "package_ops_supervised",
        409,
        "this server is an org of a shard: its supervisor runs each package operation with no server (close the org, `ferrobase package … --data`, `ferrobase build --data`, open)",
    )
}

fn needs_app_source() -> AuthError {
    AuthError::new(
        "needs_app_source",
        409,
        "this server serves a prebuilt directory: a package operation builds the app, so it needs a server of the app source",
    )
}

fn specs_of(kind: OpKind, texts: &[String]) -> Result<Vec<Spec>, OpRefused> {
    texts.iter().map(|text| Spec::parse(kind, text).map_err(|text| OpRefused::of_text(&text, "invalid_spec"))).collect()
}

/// The refusal `set_changed` when a package of `expected` has no row, another version than the one that it names, or
/// (from git) another commit.
fn set_changed(expected: &BTreeMap<String, Expected>, rows: &[ferrobase_data::PackageRow]) -> Option<OpRefused> {
    let same = |row: &ferrobase_data::PackageRow, expected: &Expected| {
        row.version == expected.version && expected.sha.as_ref().is_none_or(|sha| npm::git_of(row).is_some_and(|source| source.sha == *sha))
    };
    let changed: Vec<&str> = expected
        .iter()
        .filter(|(name, expected)| !rows.iter().any(|row| row.name == **name && same(row, expected)))
        .map(|(name, _)| name.as_str())
        .collect();
    if changed.is_empty() {
        return None;
    }
    // A move to another commit of the version is a change of the installed version of a package from git.
    let message = format!("the installed version of {} changed since the plan of this operation", changed.join(", "));
    Some(OpRefused::new("set_changed", message))
}

/// The row of the operation `id`.
async fn row_of(database: Arc<Database>, id: String) -> Result<OpRow, AuthError> {
    let of = id.clone();
    blocking(move || database.op(&of))
        .await?
        .map_err(storage)?
        .ok_or_else(|| AuthError::new("operation_unknown", 404, format!("no operation has the id {id}")))
}

/// The answer of the start of an operation of the system path, and the end signal of its task, when it has one.
pub(crate) type Started = (Value, Option<TaskEnd>);

/// The signal of the end of one operation task.
pub(crate) type TaskEnd = tokio::sync::oneshot::Receiver<()>;

/// True when the end of the row of the operation `id` was written; else the error goes to the log.
fn end_recorded(id: &str, written: Result<Result<(), ferrobase_data::database::WriteError>, AuthError>) -> bool {
    let error = match written {
        Ok(Ok(())) => return true,
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.message,
    };
    tracing::error!(operation = %id, error = %error, "the end of the operation was not recorded");
    false
}

/// The most ids that `Operations` keeps of operations whose end was not written; the oldest goes first.
const UNRECORDED_ENDS_MAX: usize = 100;

/// Notes the end of the task of the operation `id`: only an end that was not written is kept.
fn note_end(unrecorded: &mut BTreeSet<String>, id: String, recorded: bool) {
    if recorded {
        return;
    }
    unrecorded.insert(id);
    // An id is a ULID, so the first one is the oldest.
    while unrecorded.len() > UNRECORDED_ENDS_MAX {
        unrecorded.pop_first();
    }
}

/// The row of an operation whose task is over: `operation_end_unrecorded` when it is still active.
fn ended(row: OpRow) -> Result<OpRow, AuthError> {
    if matches!(row.state, OpState::Planned | OpState::Running) {
        let message = format!("the task of the operation {} is over, and the end of its row was not written", row.id);
        return Err(AuthError::new("operation_end_unrecorded", 500, message));
    }
    Ok(row)
}

/// The answer of a refusal of a plan: `{refused: {code, message, details}}`. Its code is a code of the planner or of a
/// step-1 check, which the CLI shows as it shows a refusal with no server.
fn refusal(refused: &OpRefused) -> Value {
    json!({ "refused": { "code": refused.code, "message": refused.message, "details": refused.details } })
}

/// The count of one start of an operation (`Operations::starting`): its drop counts the end.
struct Starting<'a>(&'a tokio::sync::watch::Sender<usize>);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// Runs `work` on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, AuthError> {
    ferrobase_log::spawn_blocking(work).await.map_err(|_| AuthError::storage("a blocking step of the operation stopped"))
}

impl Operations {
    pub(crate) fn new(parts: OperationsParts) -> Arc<Operations> {
        Arc::new(Operations {
            parts,
            stop: tokio::sync::watch::Sender::new(false),
            starting: tokio::sync::watch::Sender::new(0),
            task: std::sync::Mutex::new(None),
            ends: tokio::sync::watch::Sender::new(BTreeSet::new()),
        })
    }

    /// A control op `package.*` of `actor` (the peer of the control socket). In an org of a shard each op that changes the
    /// set or its grants (install, upgrade, downgrade, uninstall, grant, revoke) is refused with `package_ops_supervised`
    /// before it reads its arguments (plan 9-1, ruling 2c): the supervisor runs it with no server (close, `ferrobase
    /// package … --data`, `ferrobase build --data`, open). The read `package.ops` still answers, and an op that this
    /// server does not have is `unknown_op`.
    pub(crate) async fn run(self: &Arc<Self>, actor: &ferrobase_auth::Actor, op: &str, args: Value) -> Result<Value, AuthError> {
        /// A change of the set, or of the grants of a package.
        enum Change {
            Set(OpKind),
            Grants(GrantChange),
        }
        let change = match op {
            "package.ops" => return self.ops(args).await,
            "package.install" => Change::Set(OpKind::Install),
            "package.upgrade" => Change::Set(OpKind::Upgrade),
            "package.downgrade" => Change::Set(OpKind::Downgrade),
            "package.uninstall" => Change::Set(OpKind::Uninstall),
            "package.revoke" => Change::Grants(GrantChange::Revoke),
            "package.grant" => Change::Grants(GrantChange::Grant),
            _ => return Err(AuthError::new("unknown_op", 400, "this server has no such op")),
        };
        if self.parts.supervised {
            return Err(supervised());
        }
        let kind = match change {
            Change::Set(kind) => kind,
            Change::Grants(grants) => return self.grant_change(grants, args).await,
        };
        // The row names the uid of the peer of the socket (M5 of the review of Task 12).
        let actor = match actor {
            ferrobase_auth::Actor::Cli { uid } => Actor::CliPeer(*uid),
            ferrobase_auth::Actor::User { .. } | ferrobase_auth::Actor::System | ferrobase_auth::Actor::Package { .. } => Actor::Cli,
        };
        self.start(kind, args, actor).await
    }

    /// `package.revoke` and `package.grant { grant }` (plan 4f, rulings 13, 20, 28 and 36): the one-run mutex is taken with
    /// no wait (a seed run, an operation or a reload that holds it is `seed_running` or `operation_running`) and held to
    /// the end under the label of an operation; then one blocking step reads the row, checks the change, writes the row and
    /// swaps the pool generation. The answer comes after the swap. A call that runs on the old generation keeps its grant
    /// until it ends.
    async fn grant_change(self: &Arc<Self>, kind: GrantChange, args: Value) -> Result<Value, AuthError> {
        let arguments: GrantArguments =
            ferrobase_json::from_value(args).map_err(|_| AuthError::new("invalid_request", 400, "the argument is grant"))?;
        let spec = match parse_grants(&[arguments.grant]) {
            Ok(mut specs) => specs.pop().ok_or_else(|| storage("one grant text gave no grant"))?,
            Err(refused) => return Ok(refusal(&refused)),
        };
        if *self.stop.borrow() {
            return Err(stopping());
        }
        let _guard = self.parts.one_run.try_take(HOLDER_OPERATION)?;
        let live = self.parts.live.upgrade().ok_or_else(stopping)?;
        let database = self.parts.database.upgrade().ok_or_else(stopping)?;
        #[cfg(feature = "test-support")]
        let gate = self.parts.data.join(TEST_GATE);
        let done = blocking(move || {
            #[cfg(feature = "test-support")]
            if crate::test_hooks::grant_fault() == Some(crate::test_hooks::GrantFault::Gate)
                && let Err(error) = crate::test_hooks::grant_gate(&gate)
            {
                return Err(GrantFailure::Failed(AuthError::new("test_gate", 500, error.to_string())));
            }
            grant_work(&live, &database, &spec, kind)
        })
        .await?;
        match done {
            Ok(answer) => Ok(answer),
            Err(GrantFailure::Refused(refused)) => Ok(refusal(&refused)),
            Err(GrantFailure::Failed(error)) => Err(error),
        }
    }

    /// The stop of `serve` (ruling 51): an operation before its hold is cancelled (`failed`, `stopped`), the hold is waited
    /// for, and the drain is cut. It waits first for each start that is still in its plan or its record (M1 of the review
    /// of Task 12): such a start sees the stop and spawns no task, or spawns its task before this wait ends. Resolves when
    /// the task of the operation ended.
    pub(crate) async fn stop(&self) {
        self.stop.send_replace(true);
        let mut starting = self.starting.subscribe();
        let _ = starting.wait_for(|count| *count == 0).await;
        let task = self.task.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Counts a start until its drop (`stop` waits for it).
    fn starting(&self) -> Starting<'_> {
        self.starting.send_modify(|count| *count += 1);
        Starting(&self.starting)
    }

    fn context(&self) -> Option<Context> {
        let parts = &self.parts;
        Some(Context {
            live: parts.live.upgrade()?,
            hub: parts.hub.upgrade()?,
            site: parts.site.upgrade()?,
            database: parts.database.upgrade()?,
            auth: parts.auth.upgrade()?,
            files: parts.files.upgrade()?,
            mail: parts.mail.upgrade()?,
            push: parts.push.upgrade()?,
            convert: parts.convert.upgrade()?,
            thumbs: parts.thumbs.clone(),
            jobs: parts.jobs.upgrade()?,
            after: parts.after.upgrade()?,
            cron: match &parts.cron {
                Some(cron) => Some(cron.upgrade()?),
                None => None,
            },
            rust: parts.rust.upgrade()?,
            channels: parts.channels.clone(),
            yjs_triggers: parts.yjs_triggers.clone(),
        })
    }

    /// A copy of the settings of the start for one plan (the plan adds the keys of the new set to its registry).
    fn dir(&self) -> DirSettings {
        let dir = &self.parts.dir;
        DirSettings {
            server_code: dir.server_code.clone(),
            counts: dir.counts.clone(),
            files: dir.files.clone(),
            timer: dir.timer.clone(),
            layers: dir.layers.clone(),
            registry: dir.registry.clone(),
            auth: dir.auth.clone(),
            env_values: dir.env_values.clone(),
            stop: Some(self.stop.subscribe()),
        }
    }

    /// Steps 1 and 2 of `package.<kind>`, and the task of the other steps; the answer comes at once (ruling 25).
    async fn start(self: &Arc<Self>, kind: OpKind, args: Value, actor: Actor) -> Result<Value, AuthError> {
        let arguments: OpArguments = ferrobase_json::from_value(args).map_err(|_| {
            AuthError::new(
                "invalid_request",
                400,
                "the arguments are specs, dryRun, allowDataLoss, filesGone, skipMemoryCheck, keepPrebuiltNative, newStoreBinary, grants and grantAll",
            )
        })?;
        if self.parts.prebuilt {
            return Err(needs_app_source());
        }
        let grants = match parse_grants(&arguments.grants) {
            Ok(grants) => grants,
            Err(refused) => return Ok(refusal(&refused)),
        };
        let specs = match specs_of(kind, &arguments.specs) {
            Ok(specs) => specs,
            Err(refused) => return Ok(refusal(&refused)),
        };
        let request = OpRequest {
            kind,
            specs,
            dry_run: arguments.dry_run,
            allow_data_loss: arguments.allow_data_loss,
            files_gone: arguments.files_gone,
            skip_memory_check: arguments.skip_memory_check,
            keep_prebuilt_native: arguments.keep_prebuilt_native,
            new_store_binary: arguments.new_store_binary,
            grants,
            grant_all: arguments.grant_all,
            keep_range: false,
            expect_from: BTreeMap::new(),
            actor,
        };
        Ok(self.begin(request).await?.0)
    }

    /// The system path of an automatic upgrade and of its way back: as `package.<kind>` of the control socket, with the
    /// actor `system`, no `allowDataLoss` and no grant. With the answer comes the end signal of the task, when the
    /// operation has one: `wait_end` takes it.
    pub(crate) async fn run_system(self: &Arc<Self>, kind: OpKind, request: SystemRequest) -> Result<Started, AuthError> {
        let SystemRequest { specs: texts, dry_run, keep_range, expect_from } = request;
        // The two refusals of `run` and `start` that hold for each caller.
        if self.parts.supervised {
            return Err(supervised());
        }
        if self.parts.prebuilt {
            return Err(needs_app_source());
        }
        let specs = match specs_of(kind, &texts) {
            Ok(specs) => specs,
            Err(refused) => return Ok((refusal(&refused), None)),
        };
        let request = OpRequest {
            kind,
            specs,
            dry_run,
            allow_data_loss: false,
            files_gone: false,
            skip_memory_check: false,
            keep_prebuilt_native: false,
            new_store_binary: false,
            grants: Vec::new(),
            grant_all: false,
            keep_range,
            expect_from,
            actor: Actor::System,
        };
        self.begin(request).await
    }

    /// The row of the operation `id` when it ended: after its task too, so the one-run mutex of it is free. `id` and
    /// `task_end` are of one answer of `run_system`.
    ///
    /// # Errors
    /// `operation_unknown`, a storage error, `operation_end_unrecorded` when the task is over and the row is still
    /// active (its end was not written), or `unavailable_here` when `serve` stops before the end.
    pub(crate) async fn wait_end(&self, id: &str, task_end: TaskEnd) -> Result<OpRow, AuthError> {
        let database = self.parts.database.upgrade().ok_or_else(stopping)?;
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            // Only a runtime that ends drops the task with no signal.
            sent = task_end => sent.map_err(|_| stopping())?,
            _ = stop.wait_for(|stopped| *stopped) => return Err(stopping()),
        }
        ended(row_of(database, id.to_string()).await?)
    }

    /// Steps 1 and 2 of one request, and the task of the other steps.
    async fn begin(self: &Arc<Self>, request: OpRequest) -> Result<Started, AuthError> {
        let _starting = self.starting();
        if *self.stop.borrow() {
            return Err(stopping());
        }
        // Held from step 1 to the end of step 7 (Global Constraints); a refusal names the holder (ruling 2).
        let mut guard = RunGuard::new(self.parts.one_run.try_take(HOLDER_OPERATION)?);
        let context = self.context().ok_or_else(stopping)?;
        // Read under the mutex: no operation changes a version from here to the end of this one.
        if !request.expect_from.is_empty() {
            let database = context.database.clone();
            let rows = blocking(move || database.package_rows()).await?.map_err(storage)?;
            if let Some(refused) = set_changed(&request.expect_from, &rows) {
                tracing::error!(code = %refused.code, "operation_refused: {refused}");
                return Ok((refusal(&refused), None));
            }
        }
        let mut dir = self.dir();
        let (app_dir, data) = (self.parts.app_dir.clone(), self.parts.data.clone());
        let planned = plan_step(&app_dir, &data, &request, &mut dir, self.parts.rust_packages.clone(), MemoryCheck::AtLoad).await;
        let planned = match planned {
            Ok(planned) => {
                // `plan_step` trimmed after a refusal and a dry run; from here each end trims when the guard drops.
                if planned.npm_source.is_some() && !request.dry_run {
                    guard.trim = Some((app_dir.clone(), data.clone()));
                }
                self.native_plan(planned, &context, NativeAsk::of(&request)).await
            }
            Err(refused) => Err(refused),
        };
        let (planned, native) = match planned {
            Ok(planned) => planned,
            Err(refused) => {
                tracing::error!(code = %refused.code, "operation_refused: {refused}");
                return Ok((refusal(&refused), None));
            }
        };
        if request.dry_run {
            return Ok((json!({ "operation": Value::Null, "plan": planned.plan, "state": OpState::Planned.as_str() }), None));
        }
        // A stop that came during the plan: no row is begun (M1).
        if *self.stop.borrow() {
            return Err(stopping());
        }
        let (database, plan, kind_text, actor_text) =
            (context.database.clone(), planned.plan.clone(), request.kind.as_str(), request.actor.text());
        let id = blocking(move || {
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::Begin) {
                return Err(ferrobase_data::database::WriteError::Storage(
                    "the record of the operation cannot be written (test fault)".to_string(),
                ));
            }
            database.op_begin(kind_text, &plan, &actor_text)
        })
        .await?
        .map_err(|error| AuthError::new(error.code(), 409, error.to_string()))?;
        step_line(&id, "plan", "ok");
        let answer = json!({ "operation": id, "plan": planned.plan, "state": OpState::Planned.as_str() });
        let (ended, task_end) = tokio::sync::oneshot::channel();
        let task = self.spawn_task(Task { context, planned, id, request, dir, guard, native }, ended);
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        Ok((answer, Some(task_end)))
    }

    /// Spawns the task of steps 3 to 7 of one operation; `ended` gets a message when the task ended. A panic of the task
    /// ends the row `failed` with `operation_panicked` (M5 of the review of Task 13): a `package.ops` waiter and a reload
    /// that waits get a failed operation, not a stop.
    fn spawn_task(self: &Arc<Self>, task: Task, ended: tokio::sync::oneshot::Sender<()>) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        let (database, id) = (task.context.database.clone(), task.id.clone());
        ferrobase_log::spawn(async move {
            let run = std::panic::AssertUnwindSafe(this.run_task(task));
            let recorded = if let Ok(recorded) = futures_util::FutureExt::catch_unwind(run).await {
                recorded
            } else {
                tracing::error!(operation = %id, "operation_panicked: the task of the operation panicked");
                let error = step_error("operation_panicked", "task", "the task of the operation panicked");
                let end_id = id.clone();
                // A panic after the commit leaves the change in the database: the row says so (ruling 28; M2 of the final
                // review), as `end_of_hold` reads it.
                let end = move || {
                    let committed = database.op(&end_id).ok().flatten().is_some_and(|row| row.step.as_deref() == Some("committed"));
                    let state = if committed { OpState::DoneWithErrors } else { OpState::Failed };
                    database.op_end(&end_id, state, Some(&error))
                };
                end_recorded(&id, blocking(end).await)
            };
            // The task is over: its guard of the one-run mutex is dropped, and its last write was tried.
            this.ends.send_modify(|unrecorded| note_end(unrecorded, id, recorded));
            // A caller that waits no more dropped its receiver.
            let _ = ended.send(());
        })
    }

    /// A `SIGHUP` whose build has another base set or schema (ruling 50): the change of the set as one `base_set`
    /// operation of actor `sighup`, through the live steps. `guard` is the one-run mutex that the reload took (it waited
    /// for an operation or a seed run); the operation holds it to its end. The plan loads the app with the operator rows of
    /// the live generation and never uninstalls an operator package; it downgrades and uninstalls nothing (no
    /// `--allow-*` of a reload). Resolves when the operation ended: its id and its end state.
    ///
    /// # Errors
    /// The refusal of the plan (nothing was written), or a stop of `serve`.
    pub(crate) async fn base_set(self: &Arc<Self>, guard: OneRunGuard) -> Result<(String, OpState), OpRefused> {
        let _starting = self.starting();
        let stopped = || OpRefused::new("stopping", "the server is stopping");
        if *self.stop.borrow() {
            return Err(stopped());
        }
        let context = self.context().ok_or_else(stopped)?;
        let mut dir = self.dir();
        let (app_dir, data) = (self.parts.app_dir.clone(), self.parts.data.clone());
        let operator = context.live.current().operator.clone();
        let app = crate::app::App::load_in(
            &app_dir,
            &data,
            &crate::core_package::ManagerRoles::of(&dir.auth),
            self.parts.rust_packages.clone(),
            &operator,
        )
        .await
        .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "app_invalid"))?;
        crate::rust_runtime::check_paths(&app).map_err(|error| OpRefused::of_text(&format!("{error:#}"), "path_conflict"))?;
        // The stored values as the next start reads them: one that the new set refuses is not in use.
        crate::stored_settings::settle_packages(&mut dir.layers, &dir.registry, &data, &app.packages)
            .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "package_setting_invalid"))?;
        let settings = crate::package_settings::resolve_package_settings(&app.packages, &dir.layers, &mut dir.registry)
            .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "package_setting_invalid"))?;
        let pool_settings = app
            .pool_settings(dir.server_code.pool(), settings.config.clone(), &dir.counts)
            .map_err(|error| OpRefused::new("plan_internal_error", format!("{error:#}")))?;
        let memory_need = crate::memory::pool_need_bytes(&pool_settings);
        let mut secret_keys: Vec<String> = dir.registry.secret_keys().map(String::from).collect();
        secret_keys.extend(settings.secret_keys);
        // The reads of the plan block (the database, the `dbstat` counts): on a blocking thread, with the app back after.
        let (plan, app) = ferrobase_log::spawn_blocking(move || {
            let read = super::record::read_only(&data)
                .map_err(|error| OpRefused::new("plan_internal_error", format!("{error:#}")))?
                .ok_or_else(|| OpRefused::new("no_database", "the database is gone"))?;
            let plan = super::base_set::plan_base_set(&read, &app, &super::base_set::Allow::default())?;
            Ok::<_, OpRefused>((plan, app))
        })
        .await
        .map_err(|_| OpRefused::new("plan_internal_error", "the plan of the reload stopped"))??;
        let planned = plan.into_planned(app, settings.config, secret_keys, memory_need);
        // A reload has no `--keep-prebuilt-native` and no `--new-store-binary`: a change of the schema version of a prebuilt
        // platform, and a native module that an update line lacks, are refused.
        let ask = NativeAsk { keep_prebuilt: false, new_store_binary: false, dry_run: false, operation: false };
        let (planned, native) = self.native_plan(planned, &context, ask).await?;
        // A stop that came during the plan: no row is begun (M1).
        if *self.stop.borrow() {
            return Err(stopped());
        }

        let (database, plan_json) = (context.database.clone(), planned.plan.clone());
        let id = blocking(move || database.op_begin(OpKind::BaseSet.as_str(), &plan_json, &Actor::Sighup.text()))
            .await
            .map_err(|error| OpRefused::new(error.code, error.message))?
            .map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
        step_line(&id, "plan", "ok");
        let request = OpRequest {
            kind: OpKind::BaseSet,
            specs: Vec::new(),
            dry_run: false,
            allow_data_loss: false,
            files_gone: false,
            skip_memory_check: false,
            keep_prebuilt_native: false,
            new_store_binary: false,
            // A base set takes no grant: each app package gets what its manifest asks (ruling 11 of plan 4f).
            grants: Vec::new(),
            grant_all: false,
            keep_range: false,
            expect_from: BTreeMap::new(),
            actor: Actor::Sighup,
        };
        // The task of the operation is the one that a stop of `serve` waits for (ruling 51); the reload waits for its end.
        let (ended, end) = tokio::sync::oneshot::channel();
        let guard = RunGuard::new(guard);
        let task = self.spawn_task(Task { context, planned, id: id.clone(), request, dir, guard, native }, ended);
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        // The task sends at its end, also after a panic of the operation; only a runtime that ends drops it unsent.
        end.await.map_err(|_| stopped())?;
        let database = self.parts.database.upgrade().ok_or_else(stopped)?;
        let row_id = id.clone();
        let row = blocking(move || database.op(&row_id))
            .await
            .map_err(|error| OpRefused::new(error.code, error.message))?
            .map_err(|error| OpRefused::new("storage", error.to_string()))?
            .ok_or_else(|| OpRefused::new("operation_unknown", format!("no operation has the id {id}")))?;
        Ok((id, row.state))
    }

    /// The native part of the plan (Task 14): the schema version of the new set (read on a blocking thread: it reads the
    /// migration files), the platforms to build, and the prebuilt platforms whose bundle the new schema version makes
    /// stale. Such a platform is refused with `prebuilt_native_stale` (its clients would get 4005 and find no update)
    /// unless `--keep-prebuilt-native`; with it the plan names it in its warnings. Then the native check (ruling 19 of plan
    /// 4e): with no `--native` it is skipped (one `info` line `native_check_skipped` for an operation request); else the
    /// plan gets `nativeModules`, and a line whose binaries lack a module of the new set ([`native_lines`]; never a line
    /// of the app's own fingerprint, ruling 19a) refuses the plan with `native_modules_changed` unless
    /// `--new-store-binary` (step 7 then retires the line) or `--dry-run`.
    async fn native_plan(&self, mut planned: Planned, context: &Context, ask: NativeAsk) -> Result<(Planned, NativePlan), OpRefused> {
        let native = &self.parts.native;
        let prebuilt = &self.parts.prebuilt_platforms;
        if native.platforms.is_empty() && ask.operation {
            native_check_skipped("this server has no --native");
        }
        if native.platforms.is_empty() && prebuilt.is_empty() {
            return Ok((planned, NativePlan::default()));
        }
        let channel = self.channel();
        let (data, platforms, check_channel) = (self.parts.data.clone(), native.platforms.clone(), channel.clone());
        let (planned_back, schema_version, lines) = ferrobase_log::spawn_blocking(move || {
            let version = backend::schema_version_of(&planned.new_app);
            let new = native_modules_of(&planned.new_app);
            let lines = if platforms.is_empty() {
                None
            } else {
                Some(
                    native_lines(&planned.new_app.dir, &data, &check_channel, &platforms, &new)
                        .map(|(lines, unreadable)| (ferrobase_packages::plan::NativeModules { new, lines }, unreadable)),
                )
            };
            (planned, version, lines)
        })
        .await
        .map_err(|_| OpRefused::new("plan_internal_error", "the schema version of the new set was not computed"))?;
        planned = planned_back;
        let schema_version = schema_version.map_err(|error| OpRefused::new("plan_internal_error", format!("{error:#}")))?;
        let mut retire = Vec::new();
        if let Some((modules, unreadable)) = lines.transpose()? {
            let changed = modules.changed_lines();
            if !unreadable.is_empty() && !ask.new_store_binary && !ask.dry_run {
                return Err(native_line_unreadable(ask, &channel, &unreadable));
            }
            if !changed.is_empty() && !ask.new_store_binary && !ask.dry_run {
                return Err(native_modules_changed(ask, &channel, &changed));
            }
            if ask.new_store_binary {
                for line in changed {
                    let platform: Platform =
                        line.platform.parse().map_err(|reason: String| OpRefused::new("plan_internal_error", reason))?;
                    retire.push((platform, line.fingerprint.clone()));
                }
                retire.extend(unreadable.into_iter().map(|line| (line.platform, line.fingerprint)));
            }
            let value = serde_json::to_value(&modules).map_err(|error| OpRefused::new("plan_internal_error", error.to_string()))?;
            if let Some(plan) = planned.plan.as_object_mut() {
                plan.insert("nativeModules".to_string(), value);
            }
        }
        let build: Vec<Platform> =
            native.platforms.iter().copied().filter(|platform| !prebuilt.contains(platform)).fold(Vec::new(), |mut platforms, platform| {
                if !platforms.contains(&platform) {
                    platforms.push(platform);
                }
                platforms
            });
        let stale_prebuilt: Vec<Platform> =
            if schema_version == context.live.current().schema_version { Vec::new() } else { prebuilt.clone() };
        if !stale_prebuilt.is_empty() {
            let names: Vec<String> = stale_prebuilt.iter().map(ToString::to_string).collect();
            if !ask.keep_prebuilt {
                let mut refused = OpRefused::new(
                    "prebuilt_native_stale",
                    format!(
                        "the operation changes the schema version, and the bundles of {} come from --prebuilt-native: their clients would get 4005 and find no update. Build and publish new bundles of these platforms, or pass --keep-prebuilt-native to go on (their clients have no sync until a new bundle is published)",
                        names.join(", ")
                    ),
                );
                refused.details = names;
                return Err(refused);
            }
            let warning = format!(
                "prebuilt_native_stale: the clients of {} get 4005 and have no sync until a new bundle is published (--keep-prebuilt-native)",
                names.join(", ")
            );
            if let Some(warnings) = planned.plan.get_mut("warnings").and_then(Value::as_array_mut) {
                warnings.push(Value::String(warning));
            }
        }
        Ok((planned, NativePlan { build, schema_version, stale_prebuilt, retire }))
    }

    /// The update channel of this server (`--channel`, else `production`): the native check and step 7 use the same one.
    fn channel(&self) -> crate::ota::Channel {
        self.parts.native.channel.clone().unwrap_or_else(crate::ota::Channel::production)
    }

    /// The build directory of the operation `id`.
    fn ops_dir(&self, id: &str) -> PathBuf {
        self.parts.data.join("packages").join("ops").join(id)
    }

    /// Steps 3 to 7, then the end of the row; the guard of the one-run mutex goes at the end. False when the end of the
    /// row was not written.
    async fn run_task(&self, task: Task) -> bool {
        let Task { context, planned, id, request, dir, guard, native } = task;
        let ops_dir = self.ops_dir(&id);
        let (state, error) = self.steps(&context, planned, &id, &request, &dir, native).await;
        // Only an operation whose swap did not run (`failed`) leaves its build output unused: after the swap (`done`, and
        // `done_with_errors` after the commit) the live site serves from it and owns it (I2 of the review of Task 12).
        if state == OpState::Failed
            && let Err(error) = tokio::fs::remove_dir_all(&ops_dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(operation = %id, error = %error, "the build directory of the operation was not removed");
        }
        let (database, end_id, end_error) = (context.database.clone(), id.clone(), error.clone());
        let end = move || {
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::End) {
                return Err(ferrobase_data::database::WriteError::Storage(
                    "the end of the operation cannot be written (test fault)".to_string(),
                ));
            }
            database.op_end(&end_id, state, end_error.as_ref())
        };
        let recorded = end_recorded(&id, blocking(end).await);
        if let Some(error) = &error {
            tracing::error!(operation = %id, code = %error["code"].as_str().unwrap_or_default(), "operation_failed");
        }
        // The trim of npm work runs here, after the end of the row and the drain of the old pool, before the mutex goes
        // (ruling 17 of plan 4g): the tree of the lock rows that the database holds now comes back (the last good state after
        // a failure), then what no row names is deleted. A panic of the task drops the guard too, so it trims as well.
        drop(guard);
        drop(context);
        recorded
    }

    /// The stop of `serve`, or `work` (a step before the hold): a stop cancels the step (ruling 51).
    async fn until_stop<T>(&self, step: &str, work: impl Future<Output = Result<T, Ended>>) -> Result<T, Ended> {
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => {
                Err((OpState::Failed, Some(step_error("stopped", step, "the server stopped during the operation"))))
            }
            result = work => result,
        }
    }

    /// Steps 3 to 7 (ruling 25): the end state and the error JSON.
    async fn steps(
        &self,
        context: &Context,
        planned: Planned,
        id: &str,
        request: &OpRequest,
        dir: &DirSettings,
        native: NativePlan,
    ) -> Ended {
        let ops_dir = self.ops_dir(id);
        let ops_dir = ops_dir.as_path();
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::TaskPanic) {
            std::panic::panic_any("the task of the operation panicked (test fault)");
        }
        let failed = |code: &str, step: &str, message: String| -> Ended {
            step_line(id, step, "failed");
            (OpState::Failed, Some(step_error(code, step, &message)))
        };
        let record = |step: &'static str| {
            let (database, id) = (context.database.clone(), id.to_string());
            async move {
                match blocking(move || database.op_set(&id, OpState::Running, step)).await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(error.to_string()),
                    Err(error) => Err(error.message),
                }
            }
        };

        // Step 2 of an npm operation (ruling 17 of plan 4g): the tarball of each new lock row goes in the store, then the
        // module tree and the links of the new set are made. The source ends a fetch at the stop of `serve` (ruling 51 of
        // plan 4c). Neither runs as a future that the stop drops: a blocking write of the store or of the tree that went on
        // after the stop could run beside the trim at the end of the task. The module tree is the first part of step 3, so
        // the step `build` is recorded here and not again below.
        let npm_work = planned.npm_source.is_some() && planned.npm.is_some();
        if let (Some(source), Some(npm_plan)) = (&planned.npm_source, &planned.npm) {
            if let Err(message) = record("fetch").await {
                return failed("storage", "fetch", message);
            }
            let fetched = npm::fetch_npm(source, npm_plan).await;
            if *self.stop.borrow() {
                return failed("stopped", "fetch", "the server stopped during the operation".to_string());
            }
            if let Err(refused) = fetched {
                return failed(&refused.code, "fetch", refused.message);
            }
            step_line(id, "fetch", "ok");
            if let Err(message) = record("build").await {
                return failed("storage", "build", message);
            }
            if let Err(error) = npm::build_npm(source, npm_plan).await {
                return failed("build_failed", "build", format!("{error:#}"));
            }
        }

        // Step 3: the web files and the server bundle of the new set.
        let built = self.until_stop("build", async {
            if !npm_work {
                record("build").await.map_err(|message| failed("storage", "build", message))?;
            }
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::BuildGate) {
                fault::build_gate(&self.parts.data.join(TEST_GATE))
                    .await
                    .map_err(|error| failed("test_gate", "build", error.to_string()))?;
            }
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::Build) {
                return Err(failed("build_failed", "build", "the build failed (test fault)".to_string()));
            }
            let loaded = self.build(&planned, ops_dir, dir).await.map_err(|message| failed("build_failed", "build", message))?;
            let built = self.build_native(&planned, ops_dir, &native).await.map_err(|message| failed("build_failed", "build", message))?;
            Ok((loaded, built))
        });
        let (loaded, built) = match built.await {
            Ok(built) => built,
            Err(ended) => return ended,
        };
        step_line(id, "build", "ok");

        // Step 4: the memory check, the pool of the new set and its services; then the stop of the uninstalled Rust
        // packages (ruling 7), the last step before the hold.
        let pool = self.until_stop("load", async {
            record("load").await.map_err(|message| failed("storage", "load", message))?;
            // The free memory comes from files of `/proc` and of the cgroup: read on a blocking thread.
            let free = ferrobase_log::spawn_blocking(free_memory)
                .await
                .map_err(|error| failed("memory_read_failed", "memory", format!("the free memory was not read: {error}")))?;
            memory_check(request, planned.memory_need, free).map_err(|refused| failed(&refused.code, "memory", refused.message))?;
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::Load) {
                return Err(failed("load_failed", "load", "the load failed (test fault)".to_string()));
            }
            let app = &planned.new_app;
            let settings = app
                .pool_settings(dir.server_code.pool(), planned.package_config.clone(), &dir.counts)
                .map_err(|error| failed("load_failed", "load", format!("{error:#}")))?;
            let pool = backend::start_pool(loaded.server.clone(), app.schema.clone(), settings, dir.timer.clone())
                .await
                .map_err(|error| failed("load_failed", "load", format!("{error:#}")))?;
            // The id of the pool is the random id of this start and the number of the generation that it will serve: no
            // other pool of this start has the number (M6 of the review of Task 12), and a pool of another start in the
            // process has another start id (plan 9-0, Task 4).
            pool.set_id(context.live.pool_id(context.live.current().number + 1));
            let services = Services {
                database: context.database.clone(),
                auth: context.auth.clone(),
                files: context.files.clone(),
                mail: context.mail.clone(),
                push: context.push.clone(),
                channels: context.channels.clone(),
                convert: context.convert.clone(),
                hub: context.hub.clone(),
                yjs_triggers: context.yjs_triggers.clone(),
                thumbs: context.thumbs.clone(),
            };
            // The commits store the `after` runs of the served pool until the swap (ruling 4 of g88): the new pool
            // publishes its hooks only in the swap.
            pool.defer_after_hooks();
            backend::attach_services(&pool, &services, app);
            // `secret set` and `secrets.get` of the new set know its secret keys (ruling 41).
            context.auth.add_secret_keys(&planned.secret_keys);
            // The native bundles go into the update store before the hold (I1 of the review of Task 14): the hold only
            // moves the current release, so the update exists when a native client gets 4005.
            let imports = self.import_native(built).await;
            Ok((pool, imports))
        });
        let (pool, imports) = match pool.await {
            Ok(loaded) => loaded,
            Err(ended) => return ended,
        };
        step_line(id, "load", "ok");
        let uninstalled = planned.uninstalled();
        let mut stopped = Vec::new();
        for package in &uninstalled {
            if context.rust.stop_one(package).await {
                stopped.push(package.clone());
            }
        }
        if *self.stop.borrow() {
            self.after_failure(context, &pool, &stopped).await;
            return (OpState::Failed, Some(step_error("stopped", "load", "the server stopped during the operation")));
        }

        // Steps 5 and 6: one hold of the writer (ruling 17). A stop waits for it (ruling 51).
        let old = context.live.current();
        let work = hold_work(
            &self.parts.data,
            dir.server_code.migration_step_limit,
            planned.hold(),
            id,
            pool.clone(),
            context.files.store().clone(),
        );
        // After the commit, inside the hold, each imported update becomes the current release of its line: before the swap
        // and its 4005 (I1 of the review of Task 14). The outcome goes to the swap and to step 7 through `releases`.
        let releases: Arc<std::sync::Mutex<Vec<PlatformRelease>>> = Arc::default();
        let work = {
            let (releases, flip) = (releases.clone(), self.release_flip(imports));
            move |conn: &mut rusqlite::Connection| -> Result<(), String> {
                work(conn)?;
                *releases.lock().unwrap_or_else(PoisonError::into_inner) = flip();
                Ok(())
            }
        };
        // R19: after the commit, only the JS packages of the new set keep their package sessions.
        let installed = planned.new_app.js_package_names();
        let Planned { new_app, new_rows, operator, package_config, data_change, .. } = planned;
        let set = NewSet {
            app: new_app,
            new_rows,
            operator,
            package_config,
            uninstalled,
            server: loaded.server.clone(),
            build_id: loaded.build_id.clone(),
            client_build_id: loaded.client_build_id.clone(),
            // One more than the generation of the writer: the hold installs it (no other operation runs meanwhile).
            write_stamp: context.database.write_generation() + 1,
        };
        // It reads the migration files and the mail templates of the new set: on a blocking thread.
        let next = {
            let (rust_packages, old, pool) = (self.parts.rust_packages.clone(), old.clone(), pool.clone());
            ferrobase_log::spawn_blocking(move || next_generation(&rust_packages, &old, set, &pool)).await
        };
        let (next_generation, next) = match next {
            Ok(Ok(next)) => next,
            Ok(Err(message)) => {
                self.after_failure(context, &pool, &stopped).await;
                return failed("plan_internal_error", "migrate", message);
            }
            Err(error) => {
                self.after_failure(context, &pool, &stopped).await;
                return failed("plan_internal_error", "migrate", format!("the next generation was not made: {error}"));
            }
        };
        // Set by the swap after the live generation serves the new pool: after a writer error, the only record of whether the
        // swap ran (M1 of the final review). The step `committed` of the row says only that the commit stands.
        let swapped = Arc::new(AtomicBool::new(false));
        // An operation that keeps the schema version and the client build id (server code only) leaves each proven client
        // current: it must not close it (I1 of the final review).
        let keeps_clients = next_generation.schema_version == old.schema_version && next_generation.client_build_id == old.client_build_id;
        #[cfg(feature = "test-support")]
        let upgrade = request.kind == OpKind::Upgrade;
        let swap = {
            let (site, live, hub) = (context.site.clone(), context.live.clone(), context.hub.clone());
            let (new_pool, new_site, version, client_build) =
                (pool.clone(), loaded.site.clone(), next_generation.schema_version.clone(), next_generation.client_build_id.clone());
            let (id, releases, swapped) = (id.to_string(), releases.clone(), swapped.clone());
            move || {
                #[cfg(feature = "test-support")]
                if fault::is(OpFault::SwapPanicEarly) || (upgrade && fault::is(OpFault::SwapPanicEarlyUpgrade)) {
                    std::panic::panic_any("the swap panicked before its first replacement (test fault)");
                }
                // Pointer replacements only (ruling 17): no lock that a writer command can wait for. The publish of the
                // `after` hooks of the new pool sends a writer command and does not wait for it: the writer reads the new
                // set before the next write that it takes after the hold.
                new_pool.publish_after_hooks();
                site.replace(new_site);
                live.replace(next_generation);
                swapped.store(true, Ordering::SeqCst);
                hub.set_generation(version, client_build);
                step_line(&id, "swap", "ok");
                // A native socket of a platform whose release did not happen stays open: its client would find no update
                // after a 4005 (I1 of the review of Task 14).
                let spared = spared_platforms(&releases.lock().unwrap_or_else(PoisonError::into_inner));
                // An operation that changes data and the generation of the clients reloads each client one time (ruling
                // 19). One that keeps the schema version and the client build (server code only), or that changes no data
                // (a `SIGHUP` of a new setting), closes only a socket that is stale or that proved nothing, as a reload
                // does: a current client has nothing to reload, and a web page would reload into the same build.
                if data_change && !keeps_clients {
                    hub.close_generation_sparing(&spared);
                } else {
                    hub.close_stale_sparing(&spared);
                }
                #[cfg(feature = "test-support")]
                if fault::is(OpFault::SwapPanic) {
                    std::panic::panic_any("the swap panicked after its last replacement (test fault)");
                }
            }
        };
        let database = context.database.clone();
        let result = match ferrobase_log::spawn_blocking(move || database.operation(work, next, swap)).await {
            Ok(result) => result,
            Err(error) => {
                self.after_failure(context, &pool, &stopped).await;
                return failed("operation_failed", "migrate", format!("the hold did not end: {error}"));
            }
        };
        let committed = match result {
            Ok(()) => {
                step_line(id, "migrate", "ok");
                None
            }
            Err(ferrobase_data::OperationError::Work(text)) => {
                step_line(id, "migrate", "failed");
                self.after_failure(context, &pool, &stopped).await;
                let error = ferrobase_json::from_str(&text).unwrap_or_else(|_| step_error("operation_failed", "migrate", &text));
                return (OpState::Failed, Some(error));
            }
            Err(ferrobase_data::OperationError::Writer(error)) => {
                step_line(id, "migrate", "failed");
                let swap_ran = swapped.load(Ordering::SeqCst);
                // The swap runs only after the commit; with no swap, the step `committed` of the row says it (ruling 28).
                let committed = swap_ran || {
                    let (database, row_id) = (context.database.clone(), id.to_string());
                    blocking(move || database.op(&row_id))
                        .await
                        .ok()
                        .and_then(|row| row.ok().flatten())
                        .is_some_and(|row| row.step.as_deref() == Some("committed"))
                };
                if !committed {
                    self.after_failure(context, &pool, &stopped).await;
                    return (OpState::Failed, Some(step_error("writer", "migrate", &error.to_string())));
                }
                if !swap_ran {
                    // The commit stands and the old generation still serves (M1 of the final review): its pool must not
                    // drain. The new pool goes, the `after` hooks of the served pool are those of the commits again, and the
                    // site owns the build output (it serves from it when its replacement ran). Only a restart serves the
                    // new set.
                    tracing::error!(operation = %id, error = %error, "operation_swap_failed: the change is in the database and the old generation serves; restart serve");
                    old.pool.publish_after_hooks();
                    self.after_failure(context, &pool, &stopped).await;
                    loaded.site.own_dir(ops_dir.to_path_buf());
                    let message = format!(
                        "the change is in the database, and the swap did not run: the old generation serves. Restart serve to serve the new set ({error})"
                    );
                    return (OpState::DoneWithErrors, Some(step_error("swap_failed", "swap", &message)));
                }
                // The change is in the database and the swap ran: the operation is done with errors (ruling 28).
                Some(step_error("writer", "migrate", &error.to_string()))
            }
        };
        // R19: the commit stands, so the JS packages of the new set become the set of the auth service, and an
        // uninstalled package ends its live sessions. The hold has no `Auth`, so this comes as soon as the hold ends; a
        // start of the old pool between the swap and here is ended by it, and one after it is refused in its write. A
        // failure leaves the sessions for the sweep of the next start, and the operation is done with errors.
        let committed = {
            let auth = context.auth.clone();
            match blocking(move || auth.set_installed_packages(&installed)).await {
                Ok(Ok(_)) => committed,
                Ok(Err(error)) | Err(error) => {
                    tracing::error!(operation = %id, error = %error.message, "package_sessions_not_ended: the change is in force; the next start ends the sessions");
                    let message =
                        format!("the change is in force, and the sessions of its removed packages did not end: {}", error.message);
                    committed.or_else(|| Some(step_error("sessions_not_ended", "swap", &message)))
                }
            }
        };
        loaded.site.own_dir(ops_dir.to_path_buf());
        if let Some(cron) = &context.cron {
            cron.pool_replaced();
        }
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::PanicAfterCommit) {
            std::panic::panic_any("the task of the operation panicked after the commit (test fault)");
        }

        // The build hooks of the new build (G67), after the swap: a request of the new build can come before they end. A
        // failed hook does not change the result of the operation. A stop drops the run: that cuts the call, its
        // transaction rolls back, there is no mark, and the next start runs the hook again.
        let mut stop = self.stop.subscribe();
        tokio::select! {
            () = pool.run_build_hooks() => {}
            _ = stop.wait_for(|stopped| *stopped) => {}
        }

        // Step 7: the end of the release (the hold made it), then the drain of the old pool (ruling 30). A stop cuts the
        // drain (ruling 51); it cannot skip the release, which the hold ran.
        let releases = std::mem::take(&mut *releases.lock().unwrap_or_else(PoisonError::into_inner));
        let published = self.publish(context, id, &native, releases).await;
        self.drain(context, &old).await;
        drop(old);
        match (committed, published) {
            (Some(error), _) | (None, Err(error)) => (OpState::DoneWithErrors, Some(error)),
            // The change is complete and released: a stop cut only the wait of the drain.
            (None, Ok(())) => (OpState::Done, None),
        }
    }

    /// Step 3, the native side: builds the bundle of each platform of `serve --native` (not one of a `--prebuilt-native`
    /// directory) for the new set into `<ops_dir>/native/<platform>`. None with no `--native`.
    async fn build_native(&self, planned: &Planned, ops_dir: &Path, native: &NativePlan) -> Result<Vec<crate::ota::BuiltNative>, String> {
        if native.build.is_empty() {
            return Ok(Vec::new());
        }
        let app = &planned.new_app;
        let server_entries = backend::server_entries_of(app);
        let client_packages = app.client_packages();
        let package_imports = app.package_imports();
        let build_identity = app.build_identity();
        let inputs = crate::ota::NativeBuildInputs {
            data: &self.parts.data,
            server_entries: &server_entries,
            client_packages: &client_packages,
            package_imports: &package_imports,
            build_identity: &build_identity,
            schema_version: &native.schema_version,
        };
        crate::ota::build_native_for(&app.dir, &native.build, &ops_dir.join("native"), inputs).await.map_err(|error| format!("{error:#}"))
    }

    /// Step 4, the native side: imports each bundle of step 3 into the update store, on a blocking thread. An import that
    /// fails is the failure of the release of its platform (the operation goes on, and ends `done_with_errors`).
    async fn import_native(&self, built: Vec<crate::ota::BuiltNative>) -> Vec<PlatformRelease> {
        if built.is_empty() {
            return Vec::new();
        }
        let platforms: Vec<Platform> = built.iter().map(|bundle| bundle.platform).collect();
        let (data, plain_js) = (self.parts.data.clone(), self.plain_js());
        let imported = blocking(move || crate::ota::import_built(&crate::ota::Store::open(&data), &built, plain_js)).await;
        match imported {
            Ok(imported) => imported
                .into_iter()
                .map(|(platform, result)| {
                    (platform, result.map(|imported| imported.update_id).map_err(|error| (error.code().to_string(), error.to_string())))
                })
                .collect(),
            Err(error) => {
                platforms.into_iter().map(|platform| (platform, Err(("release_failed".to_string(), error.message.clone())))).collect()
            }
        }
    }

    /// Whether the update store takes plain JavaScript (`--ota-allow-plain-js`, a test setting).
    fn plain_js(&self) -> crate::ota::PlainJs {
        if self.parts.native.allow_plain_js { crate::ota::PlainJs::Allow } else { crate::ota::PlainJs::Refuse }
    }

    /// The release of the imported updates, which runs inside the hold after the commit (I1 of the review of Task 14):
    /// each update becomes the current release of its line, with the source `serve`. It runs on the writer thread and
    /// waits only for the lock of the update store. An import that failed stays a failure.
    fn release_flip(&self, imports: Vec<PlatformRelease>) -> impl FnOnce() -> Vec<PlatformRelease> + Send + 'static {
        let data = self.parts.data.clone();
        let channel = self.channel();
        move || {
            if imports.is_empty() {
                return Vec::new();
            }
            let not_released = |update_id: &str, code: &str, error: &str| {
                Err((code.to_string(), format!("the update {update_id} is imported and was not released: {error}")))
            };
            let ids: Vec<String> = imports.iter().filter_map(|(_, imported)| imported.as_ref().ok().cloned()).collect();
            #[cfg(feature = "test-support")]
            let faulted = fault::is(OpFault::Publish);
            #[cfg(not(feature = "test-support"))]
            let faulted = false;
            // One hold of the lock of the store for all the releases: the sweep of one release keeps the others.
            let store = crate::ota::Store::open(&data);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
            let mut released = if faulted {
                Err(("release_failed".to_string(), "the release failed (test fault)".to_string()))
            } else {
                store
                    .release_each(&channel, &ids, crate::ota::Source::Serve, now)
                    .map_err(|error| (error.code().to_string(), error.to_string()))
            };
            let mut each = match &mut released {
                Ok(results) => std::mem::take(results).into_iter(),
                Err(_) => Vec::new().into_iter(),
            };
            imports
                .into_iter()
                .map(|(platform, imported)| {
                    let Ok(update_id) = imported else { return (platform, imported) };
                    let result = match (&released, each.next()) {
                        (Err((code, text)), _) => not_released(&update_id, code, text),
                        (Ok(_), Some(Ok(_))) => Ok(update_id.clone()),
                        (Ok(_), Some(Err(error))) => not_released(&update_id, error.code(), &error.to_string()),
                        (Ok(_), None) => not_released(&update_id, "release_failed", "the store gave no result"),
                    };
                    (platform, result)
                })
                .collect()
        }
    }

    /// Step 7, the end of the release that the hold made: loads the update service again and closes each socket that is
    /// now stale (a native client of the update of before that joined between the swap and this load), except the
    /// native sockets of a platform whose release did not happen. A failed release is one `error` line
    /// `operation_release_failed`; a prebuilt bundle that the operation made stale (`--keep-prebuilt-native`) is one `warn`
    /// line `prebuilt_native_stale`. Each gives the error `{code, step: "publish", message}`: the new generation serves.
    async fn publish(&self, context: &Context, id: &str, native: &NativePlan, releases: Vec<PlatformRelease>) -> Result<(), Value> {
        if native.build.is_empty() && native.stale_prebuilt.is_empty() && native.retire.is_empty() {
            return Ok(());
        }
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::PublishGate)
            && let Err(error) = fault::publish_gate(&self.parts.data.join(TEST_GATE)).await
        {
            tracing::error!(error = %error, "the publish gate failed");
        }
        // A platform that step 3 built and the hold did not release (the hold ended before it).
        let mut releases = releases;
        for platform in &native.build {
            if !releases.iter().any(|(released, _)| released == platform) {
                releases.push((*platform, Err(("release_failed".to_string(), "the hold ended before the release".to_string()))));
            }
        }
        let (retired, retire_failures) = self.retire_lines(id, &native.retire).await;
        if (releases.iter().any(|(_, release)| release.is_ok()) || retired)
            && let Some(service) = &self.parts.ota
        {
            service.reload().await;
        }
        let spared = spared_platforms(&releases);
        context.hub.close_stale_sparing(&spared);
        let mut failures = Vec::new();
        for (platform, release) in &releases {
            match release {
                Ok(update_id) => tracing::info!(
                    operation = %id,
                    %platform,
                    update_id = %update_id,
                    "operation_released: the native bundle of {platform} is the current release"
                ),
                Err((code, text)) => {
                    let bundle = self.ops_dir(id).join("native").join(platform.as_str());
                    failures.push((code.clone(), format!("{platform}: {text} (the bundle is in {})", bundle.display())));
                }
            }
        }
        let mut error = None;
        if let Some((code, _)) = failures.first() {
            let names: Vec<String> =
                releases.iter().filter(|(_, release)| release.is_err()).map(|(platform, _)| platform.to_string()).collect();
            let texts: Vec<&str> = failures.iter().map(|(_, text)| text.as_str()).collect();
            let message = format!(
                "the native bundles were not released: {}. The open sockets of the native clients of {} stay open; a new connection of the old bundle is refused with 4005 until `ferrobase ota publish` releases a bundle of the new set (--id with the update id while the store holds it, or --bundle with the directory before the next operation)",
                texts.join("; "),
                names.join(", ")
            );
            tracing::error!(event = "operation_release_failed", operation = %id, code = %code, "operation_release_failed: {message}");
            error = Some(step_error(code, "publish", &message));
        }
        if !native.stale_prebuilt.is_empty() {
            let names: Vec<String> = native.stale_prebuilt.iter().map(ToString::to_string).collect();
            let message = format!(
                "the schema version changed and the bundles of {} come from --prebuilt-native (--keep-prebuilt-native): their clients get 4005 and have no sync until a new bundle is published with `ferrobase ota publish`",
                names.join(", ")
            );
            tracing::warn!(event = "prebuilt_native_stale", operation = %id, "prebuilt_native_stale: {message}");
            error = error.or_else(|| Some(step_error("prebuilt_native_stale", "publish", &message)));
        }
        if let Some((code, _)) = retire_failures.first() {
            let texts: Vec<&str> = retire_failures.iter().map(|(_, text)| text.as_str()).collect();
            let message = format!(
                "the update lines whose binaries lack a native module of the new set were not retired: {}. Their binaries still get the update of before; retire each with `ferrobase ota retire`",
                texts.join("; ")
            );
            tracing::error!(event = "native_line_retire_failed", operation = %id, code = %code, "native_line_retire_failed: {message}");
            error = error.or_else(|| Some(step_error(code, "publish", &message)));
        }
        match error {
            Some(error) => {
                step_line(id, "publish", "failed");
                Err(error)
            }
            None => {
                step_line(id, "publish", "ok");
                Ok(())
            }
        }
    }

    /// Step 7, after the release: retires each update line of `lines` (`--new-store-binary`, ruling 19 of plan 4e), so a
    /// binary of that fingerprint gets 426 `update_app`. Step 1 decided the lines (ruling 19a: a line of the app's own
    /// fingerprint is never one), so the outcome of the release does not change them. Gives whether a line was retired,
    /// and the code and the text of each failure.
    async fn retire_lines(&self, id: &str, lines: &[(Platform, String)]) -> (bool, Vec<(String, String)>) {
        if lines.is_empty() {
            return (false, Vec::new());
        }
        let (data, lines, channel) = (self.parts.data.clone(), lines.to_vec(), self.channel());
        let operation = id.to_string();
        let retire = move || {
            let store = crate::ota::Store::open(&data);
            let mut retired = false;
            let mut failures = Vec::new();
            for (platform, fingerprint) in lines {
                match store.retire(&channel, platform, &fingerprint) {
                    Ok(()) => {
                        retired = true;
                        tracing::info!(operation = %operation, %platform, %fingerprint, "native_line_retired: the binaries of the line {platform} {fingerprint} lack a native module of the new set; they get 426 update_app");
                    }
                    Err(error) => failures.push((error.code().to_string(), format!("{platform} {fingerprint}: {error}"))),
                }
            }
            (retired, failures)
        };
        match blocking(retire).await {
            Ok(done) => done,
            Err(error) => (false, vec![("native_line_retire_failed".to_string(), error.message)]),
        }
    }

    /// Step 3: builds the web files and the server bundle of the new set into `ops_dir` (ruling 20), and loads them.
    async fn build(&self, planned: &Planned, ops_dir: &Path, dir: &DirSettings) -> Result<crate::LoadedBuild, String> {
        use std::os::unix::fs::PermissionsExt as _;
        let app = &planned.new_app;
        let make = {
            let ops_dir = ops_dir.to_path_buf();
            move || -> std::io::Result<()> {
                std::fs::create_dir_all(&ops_dir)?;
                // `<data>/packages`, `ops/` and `ops/<id>/`: private to the user, as the rest of the data directory.
                let parents = ops_dir.parent().into_iter().chain(ops_dir.parent().and_then(Path::parent));
                for dir in parents.chain([ops_dir.as_path()]) {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
        };
        ferrobase_log::spawn_blocking(make)
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("the build directory {} cannot be made: {error}", ops_dir.display()))?;
        let fields_modules = crate::types_command::fields_modules(app).map_err(|error| format!("{error:#}"))?;
        let maps = if self.parts.source_maps { ferrobase_build::SourceMaps::Served } else { ferrobase_build::SourceMaps::None };
        crate::build_web(app, fields_modules, ops_dir, false, maps, self.parts.data.join("cache"), crate::public_env(&dir.layers))
            .await
            .map_err(|error| format!("{error:#}"))?;
        crate::load_build(ops_dir, &dir.auth, app).await.map_err(|error| format!("{error:#}"))
    }

    /// After a failure that left the old generation: the new pool ends on a blocking thread, and a Rust package that the
    /// operation stopped stays stopped and inactive with `restart_needed` until a restart (ruling 7).
    async fn after_failure(&self, context: &Context, pool: &Arc<Pool>, stopped: &[PackageName]) {
        let pool = pool.clone();
        if let Err(error) = ferrobase_log::spawn_blocking(move || pool.retire()).await {
            tracing::error!(error = %error, "the pool of a failed operation did not end");
        }
        if stopped.is_empty() {
            return;
        }
        let current = context.live.current();
        let mut routes = current.rust_routes.clone();
        for package in stopped {
            tracing::warn!(
                event = "package_stopped_by_failed_operation",
                package = %package,
                "package_stopped_by_failed_operation: the package {package} stays stopped until a restart"
            );
            routes = routes.stopped(package.as_str());
        }
        let mut generation = current.reloaded(current.build_id.clone(), current.client_build_id.clone());
        generation.number = current.number;
        generation.reloaded = current.reloaded;
        generation.rust_routes = routes;
        // `package.list` reads the states: a stopped package is inactive (M2 of the review of Task 12).
        for state in &mut generation.states {
            if stopped.iter().any(|package| package.as_str() == state.package) {
                state.state = Activity::Inactive;
            }
        }
        context.live.replace(Arc::new(generation));
    }

    /// Step 7: waits until the `after` runs and the job runs of the old pool end, or the drain limit, then retires the old
    /// pool on a blocking thread (ruling 30). A stop of `serve` cuts the wait.
    async fn drain(&self, context: &Context, old: &Arc<Generation>) {
        let old_pool = old.pool.clone();
        let limit = drain_limit();
        let started = std::time::Instant::now();
        // The wait for the calls (routes, streams, client writes) blocks on the pool's own signal: on a blocking thread, and
        // `cancel` ends it at the stop or at the limit.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quiet = {
            let (after, jobs) = (context.after.ended_on(&old_pool), context.jobs.ended_on(&old_pool));
            let (pool, cancel) = (old_pool.clone(), cancel.clone());
            async move {
                after.await;
                jobs.await;
                let rest = limit.saturating_sub(started.elapsed());
                ferrobase_log::spawn_blocking(move || pool.wait_idle(rest, &cancel)).await.unwrap_or(false)
            }
        };
        let mut stop = self.stop.subscribe();
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => {
                tracing::warn!(generation = old.number, "drain_stopped: the server stops; the calls of the old pool are cut");
            }
            idle = tokio::time::timeout(limit, quiet) => {
                if !matches!(idle, Ok(true)) {
                    tracing::warn!(generation = old.number, "drain_limit: calls of the old pool still ran at the drain limit; they are cut");
                }
            }
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        old_pool.wake_waits();
        let retired = old_pool.clone();
        if let Err(error) = ferrobase_log::spawn_blocking(move || retired.retire()).await {
            tracing::error!(error = %error, "the old pool did not end");
        }
        tracing::info!(event = "pool_retired", generation = old.number, "pool_retired: the pool of generation {} ended", old.number);
        #[cfg(feature = "test-support")]
        context.live.note_retired(old.number, old_pool);
    }

    /// `package.ops {id?, wait?}`: the newest rows, or the row of `id`; with `wait`, when the operation ends.
    async fn ops(&self, args: Value) -> Result<Value, AuthError> {
        let OpsArguments { id, wait } =
            ferrobase_json::from_value(args).map_err(|_| AuthError::new("invalid_request", 400, "the arguments are id and wait"))?;
        let database = self.parts.database.upgrade().ok_or_else(stopping)?;
        let Some(id) = id else {
            let rows = blocking(move || database.ops(OPS_LIST_LIMIT)).await?.map_err(storage)?;
            return Ok(json!({ "ops": rows }));
        };
        let mut ends = self.ends.subscribe();
        let mut stop = self.stop.subscribe();
        loop {
            // Read before the row: the task of a noted id has made its last write.
            let unrecorded = ends.borrow_and_update().contains(&id);
            let row = row_of(database.clone(), id.clone()).await?;
            let active = matches!(row.state, OpState::Planned | OpState::Running);
            if !wait || !active || *stop.borrow() {
                return serde_json::to_value(row).map_err(storage);
            }
            if unrecorded {
                return serde_json::to_value(ended(row)?).map_err(storage);
            }
            tokio::select! {
                changed = ends.changed() => if changed.is_err() { return Err(stopping()) },
                _ = stop.wait_for(|stopped| *stopped) => {}
            }
        }
    }
}

/// What the generation of the new set takes of the plan and of the build.
struct NewSet {
    app: crate::app::App,
    new_rows: Vec<ferrobase_data::PackageRow>,
    operator: Vec<ferrobase_data::PackageRow>,
    package_config: Arc<ferrobase_js::PackageConfig>,
    uninstalled: Vec<PackageName>,
    server: ferrobase_js::Bundle,
    build_id: String,
    client_build_id: String,
    /// The generation of the writer that the hold installs.
    write_stamp: u64,
}

/// The generation of the new set and the schema and access of the writer (ruling 16). It reads the migration files and
/// the mail templates of the set: the caller runs it on a blocking thread.
fn next_generation(
    rust_packages: &RustPackages,
    old: &Arc<Generation>,
    set: NewSet,
    pool: &Arc<Pool>,
) -> Result<(Arc<Generation>, ferrobase_data::NextGeneration), String> {
    let NewSet { app, new_rows, operator, package_config, uninstalled, server, build_id, client_build_id, write_stamp } = set;
    let migrations = backend::migrations_of(&app).map_err(|error| format!("{error:#}"))?;
    let ledger: backend::Ledger =
        backend::migration_files(&migrations).into_iter().map(|(package, name, checksum)| (package, name.to_string(), checksum)).collect();
    let schema_version = crate::schema_version::schema_version(&app.compiled, &ledger);
    let access = backend::access_of(&app).map_err(|error| format!("{error:#}"))?;
    let templates = backend::load_templates(&app).map_err(|error| format!("{error:#}"))?;
    let (base_set, setting_keys, mut schema) = (crate::reload::base_set_of(&app), crate::reload::setting_keys_of(&app), app.schema.clone());
    // The writer installs the audit entries of the new pool with the schema, before the swap: no batch of the new set runs
    // with the entries of the old pool (plan risk R3 has no window here). The stamp is the number of the new generation, so
    // the writer ignores an install of a follower that read the old pool and runs after the hold.
    let provided = ferrobase_js::audit::provided(pool).map_err(|error| error.to_string())?;
    let audit = schema.audit_with(&provided, old.number + 1).map_err(|error| error.to_string())?;
    schema.set_audit(audit);
    // The help values of the new set (plan 4e, ruling 28): the tokens and the conditions of the packages that it has.
    let help_values = Arc::new(crate::help_values::help_values_now(&app, &package_config));
    let inputs = backend::BackendInputs::of_build(app, server, templates, package_config).map_err(|error| format!("{error:#}"))?;
    // A Rust package installed on the running server is inactive until the next start (ruling 7).
    let removed: Vec<String> = uninstalled.iter().map(ToString::to_string).collect();
    let installed: Vec<(String, Vec<DeclaredPath>)> = new_rows
        .iter()
        .filter(|row| row.kind == "rust" && old.rust_routes.package(&row.name).is_none())
        .map(|row| {
            let paths = rust_packages.find(&row.name).map_or_default(|package| DeclaredPath::of(&row.name, package.decl()));
            (row.name.clone(), paths)
        })
        .collect();
    let mut states: Vec<PackageState> = old.states.iter().filter(|state| !removed.contains(&state.package)).cloned().collect();
    states.extend(installed.iter().map(|(name, _)| PackageState { package: name.clone(), state: Activity::Inactive, missing: Vec::new() }));
    let generation = Generation {
        pool: pool.clone(),
        inputs: Arc::new(inputs),
        rust_routes: old.rust_routes.after_operation(&installed, &removed),
        states,
        schema_version,
        build_id,
        client_build_id,
        ledger,
        base_set,
        setting_keys,
        operator,
        number: old.number + 1,
        reloaded: false,
        write_stamp,
        handle: old.handle.clone(),
        help_values,
    };
    let next = ferrobase_data::NextGeneration { schema, access: Some(Arc::new(access)) };
    Ok((Arc::new(generation), next))
}

/// The limit of the drain: 30 s; with the feature `test-support`, `FERROBASE_TEST_DRAIN_MS` (read at each operation).
fn drain_limit() -> Duration {
    #[cfg(feature = "test-support")]
    if let Some(ms) = std::env::var("FERROBASE_TEST_DRAIN_MS").ok().and_then(|text| text.parse::<u64>().ok()) {
        return Duration::from_millis(ms);
    }
    DRAIN_LIMIT
}

#[cfg(test)]
mod tests {
    use ferrobase_packages::npm::{Integrity, Store, UnpackLimits, fake::tgz};

    use super::*;

    /// The set of the ends that were not written stays empty over many operations that end well, and keeps at most the
    /// newest `UNRECORDED_ENDS_MAX` of those that do not.
    #[test]
    fn only_the_newest_unrecorded_ends_are_kept() {
        let mut unrecorded = BTreeSet::new();
        for number in 0..1000 {
            note_end(&mut unrecorded, format!("written-{number:04}"), true);
        }
        assert_eq!(unrecorded, BTreeSet::new());

        let ids: Vec<String> = (0..UNRECORDED_ENDS_MAX + 2).map(|number| format!("lost-{number:04}")).collect();
        for id in &ids {
            note_end(&mut unrecorded, id.clone(), false);
        }
        assert_eq!(unrecorded, ids[2..].iter().cloned().collect::<BTreeSet<String>>());
    }

    /// The `RunGuard` of an operation task that its runtime drops when it shuts down: the trim runs with no panic and no
    /// wait on the runtime, and the one-run mutex is free after it; on a multi-thread runtime and on a current-thread one.
    #[test]
    fn a_run_guard_dropped_while_the_runtime_shuts_down_trims() {
        for multi in [true, false] {
            let dir = ferrobase_testlog::private_tempdir();
            std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
            let (data, app) = (dir.path().join("data"), dir.path().join("app"));
            std::fs::create_dir_all(data.join("db")).unwrap();
            std::fs::create_dir_all(&app).unwrap();
            ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap().execute_batch("CREATE TABLE other (x INTEGER)").unwrap();
            let store = Store::open(&data).unwrap();
            let bytes = tgz(&[(String::from("package.json"), br#"{"name":"x","version":"1.0.0"}"#.to_vec())]);
            let integrity = Integrity::of_bytes(&bytes);
            store.put(&integrity, &bytes, &UnpackLimits { max_bytes: 1 << 20, max_entries: 100 }).unwrap();

            let runtime = if multi {
                tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
            } else {
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
            };
            let one_run = OneRun::new();
            let mut guard = RunGuard::new(one_run.try_take(HOLDER_OPERATION).unwrap());
            guard.trim = Some((app.clone(), data.clone()));
            let (held, holding) = tokio::sync::oneshot::channel();
            ferrobase_log::spawn_on(runtime.handle(), async move {
                let _guard = guard;
                let _ = held.send(());
                std::future::pending::<()>().await;
            });
            runtime.block_on(holding).unwrap();
            assert!(store.contains(&integrity), "multi {multi}: the guard is held");
            assert!(one_run.try_take(HOLDER_OPERATION).is_err(), "multi {multi}: the mutex is held");
            drop(runtime);
            assert!(!store.contains(&integrity), "multi {multi}: the guard trimmed as the runtime shut down");
            assert!(one_run.try_take(HOLDER_OPERATION).is_ok(), "multi {multi}: the mutex is free after the trim");
        }
    }
}
