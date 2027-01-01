//! The change of the base set at a start of `serve` and on a `SIGHUP` (plan 4c, Task 13; rulings 8, 9, 20, 28, 42 and 50).
//!
//! A start reads the rows of `_packages` and the ledger on a read-only open, compares them with the set of the app and
//! refuses with each failure (`package_unavailable`, `package_removed`, `package_ahead`) before any write. Then it marks
//! the rows of operations that a process that died left (`interrupted`, or `done_with_errors` after the commit), and
//! removes the build directories that no operation holds. When the set of the app differs from the rows, the start runs
//! one `base_set` operation (actor `start`) through the same hold as an operator operation: the backup, then the downs,
//! the uninstall clean-up and the ups in one transaction, and the record. A `SIGHUP` runs the same plan through the live
//! steps of `serve` (actor `sighup`).
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};

use anyhow::Context;
use ferrobase_data::{
    PackageName, PackageRow,
    package_ops::{OpState, new_op_id, op_begin_on, op_end_on},
};
use ferrobase_migrate::{LedgerDown, LedgerEntry, PackageMigrations};
use ferrobase_packages::{
    grants::GrantInput,
    plan::{Change, ChangeKind, PlanInput},
    version::PackageVersion,
};
use serde_json::Value;

use super::request::{Actor, OpKind, OpRefused};
use super::steps::{self, HoldPlan, Planned, Removal, step_line};
use crate::{
    app::{App, Origin},
    backend::{self, AuthInputs},
    file_settings::FileSettings,
};

/// The packages that `serve --allow-downgrade` and `--allow-uninstall` name (rulings 8 and 9). `dev`, `test-server` and a
/// `SIGHUP` have none.
#[derive(Debug, Clone, Default)]
pub(crate) struct Allow {
    /// The packages that a start may downgrade from the ledger.
    pub(crate) downgrade: BTreeSet<String>,
    /// The packages of origin `app` that a start may uninstall.
    pub(crate) uninstall: BTreeSet<String>,
}

/// What a refusal tells the operator to do: the flags of `serve`, or the deletion of the data of `dev` (spec 18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hint {
    /// `serve`: `--allow-uninstall` and `--allow-downgrade`.
    Serve,
    /// `dev`: a base-set change applies at the restart of the backend, and a lost or older package needs new dev data.
    Dev,
    /// A seed run (`ferrobase seed`, a fresh seed run): it changes no package and has no flag of `serve` (M4 of the review
    /// of Task 13).
    Seed,
}

/// True when the stored version `stored` is above the version `found` of the set. A text that does not parse is never
/// ahead: the manifest check refused it before it was stored.
fn ahead(stored: &str, found: &str) -> bool {
    matches!((PackageVersion::parse(stored), PackageVersion::parse(found)), (Ok(stored), Ok(found)) if stored > found)
}

/// The refusals of a start (rulings 8 and 9): one line `code: text` for each row of `_packages` that the set of `app`
/// cannot take. A row of kind `rust` whose package the binary lacks is `package_unavailable`; a row that the set lacks is
/// `package_removed` (unless `serve --allow-uninstall` names a package of origin `app`); a row whose version is above the
/// one of the set is `package_ahead` (unless `serve --allow-downgrade` names a package of origin `app`). Reads nothing.
pub(crate) fn refusals(rows: &[PackageRow], app: &App, allow: &Allow, hint: Hint) -> Vec<String> {
    let mut lines = Vec::new();
    for row in rows {
        let name = row.name.as_str();
        let of_app = row.origin == Origin::App.as_str();
        if row.kind == "rust" && app.rust.find(name).is_none() {
            lines.push(format!(
                "package_unavailable: the package {name} is installed, and this binary does not have it; use the binary that has it, or a new data directory"
            ));
            continue;
        }
        match app.packages.iter().find(|package| package.name.as_str() == name) {
            Some(package) => {
                let found = &package.manifest.version;
                if !ahead(&row.version, found) || (hint == Hint::Serve && of_app && allow.downgrade.contains(name)) {
                    continue;
                }
                let giver = if package.rust().is_some() { "this binary has" } else { "the app has" };
                let way = match hint {
                    Hint::Serve if of_app => format!(
                        "start with --allow-downgrade {name} to run its downgrade from the migration ledger (the data that its downs drop is lost; the backup keeps it), or deploy {name} {}",
                        row.version
                    ),
                    Hint::Serve => {
                        format!("give the directory of {name} {} back, or downgrade it with `ferrobase package downgrade`", row.version)
                    }
                    Hint::Dev => "delete the dev data directory to start again".to_string(),
                    Hint::Seed => format!("give the app {name} {} back; a seed run changes no package", row.version),
                };
                lines.push(format!("package_ahead: the package {name} is installed at {} and {giver} {found}; {way}", row.version));
            }
            None => {
                if hint == Hint::Serve && of_app && allow.uninstall.contains(name) {
                    continue;
                }
                let gone = if row.kind == "rust" {
                    "the app no longer names it in ferrobase.packages and no package needs it".to_string()
                } else {
                    format!("the app no longer has packages/{name}")
                };
                let way = match hint {
                    Hint::Serve if of_app => format!("start with --allow-uninstall {name} to drop its data, or restore it"),
                    Hint::Serve => format!("run `ferrobase package uninstall {name}` with no server, or restore it"),
                    Hint::Dev => "delete the dev data directory to start again, or restore it".to_string(),
                    Hint::Seed => "restore it; a seed run changes no package".to_string(),
                };
                lines.push(format!("package_removed: the package {name} is installed and {gone}; {way}"));
            }
        }
    }
    lines
}

/// The plan of a change of the base set: what the hold needs, and the plan JSON (ruling 24, kind `base_set`).
pub(crate) struct BaseSetPlan {
    /// The plan JSON.
    pub(crate) plan: Value,
    rows: Vec<(String, String, String)>,
    ledger: Vec<LedgerEntry>,
    downs: Vec<LedgerDown>,
    removals: Vec<Removal>,
    new_rows: Vec<PackageRow>,
    record_rows: Vec<PackageRow>,
    operator: Vec<PackageRow>,
    /// The migrations of the new set, read by the plan: the hold runs them as its ups.
    migrations: Vec<PackageMigrations>,
    /// The number of changes of the set (installs, upgrades, downgrades, uninstalls).
    changes: usize,
    /// True for a database that has no row of `_packages` (a new one, or one that a start before `_packages` made): it
    /// has no recorded set, so its start is no change of a set.
    fresh: bool,
    /// The packages that the plan downgrades and uninstalls: the `--allow-*` flags that the plan uses.
    downgraded: Vec<String>,
    uninstalled: Vec<String>,
}

impl BaseSetPlan {
    /// True when the plan changes the data: a change of the set, a migration to run up or down. A plan with none (a new
    /// rule, a new setting of a package) takes no backup set, and its swap closes only the stale sockets (a ruling of the
    /// controller on Task 13).
    fn changes_data(&self) -> bool {
        let filled = |key: &str| self.plan[key].as_array().is_some_and(|items| !items.is_empty());
        self.changes > 0 || filled("up") || filled("down")
    }

    /// True when a start must run the plan as an operation: the database has a recorded set and the set of the app differs
    /// from it. Otherwise the start runs the pending migrations as before, with the set before a pending migration.
    pub(crate) fn needed_at_start(&self) -> bool {
        !self.fresh && self.changes > 0
    }

    /// The data that the downs drop: the `dataLoss` of the plan.
    fn losses(&self) -> Vec<Value> {
        self.plan["dataLoss"].as_array().cloned().unwrap_or_default()
    }

    /// What the hold of the plan needs, with the migrations that the plan read as the ups.
    fn hold(&self, app: &App) -> HoldPlan {
        HoldPlan::of(&self.rows, &self.ledger, &self.downs, &self.removals, app, &self.record_rows, self.migrations.clone())
    }

    /// The plan as the live steps of `serve` take it (a `SIGHUP`).
    pub(crate) fn into_planned(
        self,
        new_app: App,
        package_config: Arc<ferrobase_js::PackageConfig>,
        secret_keys: Vec<String>,
        memory_need: u64,
    ) -> Planned {
        let data_change = self.changes_data();
        Planned {
            data_change,
            // A start downgrades only with `--allow-downgrade`, which accepts the data loss (ruling 9); a `SIGHUP` downgrades
            // nothing (`package_ahead` refuses it).
            allow_data_loss: true,
            migrations: self.migrations,
            plan: self.plan,
            new_app,
            package_config,
            rows: self.rows,
            ledger: self.ledger,
            downs: self.downs,
            removals: self.removals,
            new_rows: self.new_rows,
            record_rows: self.record_rows,
            operator: self.operator,
            secret_keys,
            memory_need,
            npm_source: None,
            npm: None,
            lock_expected: None,
        }
    }
}

/// The text of a refusal of a start: each failure on its own line.
fn refusal_text(refused: &OpRefused) -> String {
    if refused.details.is_empty() { refused.to_string() } else { refused.details.join("\n") }
}

/// The plan of the change from the rows of `_packages` and the ledger of `conn` to the set of `app`, with every refusal
/// of a start ([`refusals`], and `ledger_old_builtin_name` for a ledger of an older Ferrobase) and of the downs
/// (`downgrade_diverged`, `uninstall_needs_down`, `no_down`, `irreversible_migration`). Reads only. The rows of origin
/// `operator` stay as they are (ruling 50).
///
/// # Errors
/// The refusal, with each failure in its details.
pub(crate) fn plan_base_set(conn: &rusqlite::Connection, app: &App, allow: &Allow) -> Result<BaseSetPlan, OpRefused> {
    let internal = |text: String| OpRefused::new("plan_internal_error", text);
    // A ledger of an older Ferrobase (its built-in package was named `core`) stops the start here, first, on the read-only
    // connection, before the database opens: the open of the backend writes before the runner reads the ledger.
    ferrobase_migrate::refuse_old_builtin_ledger(conn).map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
    let rows = if super::record::has_table(conn, "_packages").map_err(|error| internal(error.to_string()))? {
        ferrobase_data::packages::rows_on(conn).map_err(|error| internal(error.to_string()))?
    } else {
        Vec::new()
    };
    let ledger = ferrobase_migrate::ledger(conn).map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
    let lines = refusals(&rows, app, allow, Hint::Serve);
    if let Some(first) = lines.first() {
        let code = first.split_once(':').map_or("start_refused", |(code, _)| code).to_string();
        return Err(OpRefused { code, message: lines.join("; "), details: lines });
    }

    // The changes of the packages of origin `app`; an operator row is no change of the base set.
    let mut changes = Vec::new();
    let mut downgraded = Vec::new();
    for package in app.packages.iter().filter(|package| package.origin == Origin::App) {
        let name = package.name.as_str();
        let (manifest, source) = (package.manifest.clone(), package.source_json().to_string());
        let Some(row) = rows.iter().find(|row| row.name == name) else {
            changes.push(Change::Install(manifest, source));
            continue;
        };
        if ahead(&manifest.version, &row.version) {
            changes.push(Change::Upgrade(manifest, source));
        } else if ahead(&row.version, &manifest.version) {
            downgraded.push(name);
            changes.push(Change::Downgrade(manifest, source));
        }
    }
    let mut uninstall = Vec::new();
    for row in rows.iter().filter(|row| row.origin == Origin::App.as_str()) {
        if !app.packages.iter().any(|package| package.name.as_str() == row.name) {
            let package = PackageName::parse(&row.name).map_err(|error| internal(error.to_string()))?;
            changes.push(Change::Uninstall(package.clone()));
            uninstall.push(package);
        }
    }
    // No recorded set (a new database, or one that a start before `_packages` made): nothing to compare.
    let fresh = rows.is_empty();

    let installed = steps::installed_of(&rows)?;
    let binary = PackageVersion::parse(env!("CARGO_PKG_VERSION")).map_err(|error| internal(error.to_string()))?;
    // A base set takes no `--grant`: each app package gets what its manifest asks (rulings 10 and 11 of plan 4f).
    let input = PlanInput {
        kind: ChangeKind::BaseSet,
        installed: &installed,
        changes: &changes,
        binary: &binary,
        operator: false,
        grants: GrantInput::default(),
        same_version: &BTreeSet::new(),
    };
    let mut plan = ferrobase_packages::plan::plan(&input).map_err(|refusal| OpRefused {
        code: refusal.code.to_string(),
        message: refusal.details.join("; "),
        details: refusal.details,
    })?;
    let migrations = backend::migrations_of(app).map_err(|error| internal(format!("{error:#}")))?;
    let (downs, removals) = steps::downs_and_removals(conn, &ledger, &rows, &migrations, &downgraded, &uninstall, &app.rust)?;
    steps::fill_plan(conn, &mut plan, &ledger, &migrations, &downs, &removals)?;

    let record_rows = backend::app_rows(app).map_err(|error| internal(format!("{error:#}")))?;
    let changed: BTreeSet<&str> = changes
        .iter()
        .filter_map(|change| match change {
            Change::Install(manifest, _) | Change::Upgrade(manifest, _) | Change::Downgrade(manifest, _) => Some(manifest.name.as_str()),
            Change::Uninstall(_) => None,
        })
        .collect();
    let new_rows = record_rows.iter().filter(|row| changed.contains(row.name.as_str())).cloned().collect();
    let operator = rows.iter().filter(|row| row.origin == Origin::Operator.as_str()).cloned().collect();
    Ok(BaseSetPlan {
        plan: serde_json::to_value(&plan).map_err(|error| internal(error.to_string()))?,
        rows: rows.iter().map(|row| (row.name.clone(), row.version.clone(), row.origin.clone())).collect(),
        ledger,
        downs,
        removals,
        new_rows,
        record_rows,
        operator,
        migrations,
        changes: changes.len(),
        fresh,
        downgraded: downgraded.iter().map(ToString::to_string).collect(),
        uninstalled: uninstall.iter().map(ToString::to_string).collect(),
    })
}

/// One `warn` line `allow_flag_unused` for each name of `--allow-downgrade` and `--allow-uninstall` that the change of the
/// start does not use (M1 of the review of Task 13): a flag left in a service unit is seen before a later deploy that loses
/// a directory by mistake turns it into an uninstall.
fn warn_unused(allow: &Allow, plan: Option<&BaseSetPlan>) {
    let none = Vec::new();
    let (downgraded, uninstalled) = match plan.filter(|plan| plan.needed_at_start()) {
        Some(plan) => (&plan.downgraded, &plan.uninstalled),
        None => (&none, &none),
    };
    for (flag, names, used) in [("--allow-downgrade", &allow.downgrade, downgraded), ("--allow-uninstall", &allow.uninstall, uninstalled)] {
        for name in names.iter().filter(|name| !used.contains(name)) {
            tracing::warn!(
                event = "allow_flag_unused",
                flag,
                package = %name,
                "allow_flag_unused: {flag} {name} has nothing to do at this start; remove it from the command"
            );
        }
    }
}

/// The first steps of a start of `serve` (rulings 8, 9, 20 and 28), on the data directory that the start holds: the plan of
/// the change of the base set with every refusal (a read-only open: a refused start writes nothing), then the marks of
/// the operations that a process that died left, then the removal of the build directories that no operation holds.
/// `Some` when the start must run the plan as an operation ([`run_at_start`]). It blocks.
///
/// # Errors
/// A refusal (each failure on its own line), or a database or a directory that cannot be read or written.
pub(crate) fn at_start(data: &Path, app: &App, allow: &Allow) -> anyhow::Result<Option<BaseSetPlan>> {
    let planned = match super::record::read_only(data)? {
        Some(conn) => Some(plan_base_set(&conn, app, allow).map_err(|refused| anyhow::anyhow!("{}", refusal_text(&refused)))?),
        None => None,
    };
    warn_unused(allow, planned.as_ref());
    // After the refusals and before any other write (ruling 28); it makes the tree of the lock again first.
    steps::mark_crashed(data, &app.dir)?;
    clean_ops(data)?;
    Ok(planned.filter(BaseSetPlan::needed_at_start))
}

/// Removes each entry of `<data>/packages/ops/` whose name is a ULID and that is a directory, not a link (ruling 20): the
/// build output of an operation that no process runs (the caller holds the lock of the data directory and marked each
/// operation that was left `running`). Any other entry stays, with one `warn` line `ops_entry_kept`.
///
/// # Errors
/// The directory cannot be read, or an entry cannot be removed.
fn clean_ops(data: &Path) -> anyhow::Result<()> {
    let ops = data.join("packages").join("ops");
    let entries = match std::fs::read_dir(&ops) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", ops.display())),
    };
    for entry in entries {
        let path = entry.with_context(|| format!("cannot read {}", ops.display()))?.path();
        let ulid = path.file_name().and_then(|name| name.to_str()).is_some_and(ferrobase_data::is_ulid);
        // `symlink_metadata`: a link is never followed, so a link to a directory outside is not a directory here.
        let directory = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
        if ulid && directory {
            std::fs::remove_dir_all(&path).with_context(|| format!("cannot remove {}", path.display()))?;
            tracing::info!(entry = %path.display(), "ops_entry_removed: the build output of an operation that no process runs");
        } else {
            tracing::warn!(
                event = "ops_entry_kept",
                entry = %path.display(),
                "ops_entry_kept: an entry of packages/ops that is not the build directory of an operation stays"
            );
        }
    }
    Ok(())
}

/// What the start-time operation needs of the start.
pub(crate) struct StartRun<'a> {
    pub(crate) data: &'a Path,
    /// The app of the start: the new set.
    pub(crate) app: &'a App,
    /// The pool of the start: it runs the data steps (the stored downs included).
    pub(crate) pool: Arc<ferrobase_js::Pool>,
    pub(crate) auth: &'a AuthInputs,
    pub(crate) files: &'a FileSettings,
    /// `--migration-step-limit-ms`.
    pub(crate) step_limit: Duration,
}

/// Runs `plan` as a `base_set` operation of actor `start` (rulings 8, 9 and 15): the row, then one hold of the writer of the
/// database with the new schema (the backup set, then the downs, the uninstall clean-up, the ups and the record in one
/// transaction), then the end of the row. A data loss of `--allow-downgrade` is logged, one `warn` line for each item. It
/// blocks; the caller holds the lock of the data directory, and no client is connected.
///
/// # Errors
/// The row cannot be written, or the operation failed (its row is `failed`, and the database is as it was).
pub(crate) fn run_at_start(plan: &BaseSetPlan, run: &StartRun<'_>) -> anyhow::Result<()> {
    for loss in plan.losses() {
        tracing::warn!(
            event = "start_data_loss",
            package = %loss["package"].as_str().unwrap_or_default(),
            file = %loss["file"].as_str().unwrap_or_default(),
            table = %loss["table"].as_str().unwrap_or_default(),
            column = %loss["column"].as_str().unwrap_or_default(),
            rows = loss["rows"].as_u64().unwrap_or(0),
            "start_data_loss: a down of the start drops this data; the backup set of the operation keeps it"
        );
    }
    let now = steps::now_ms();
    let id = new_op_id(now);
    let conn = steps::record_conn(run.data)?;
    op_begin_on(&conn, &id, OpKind::BaseSet.as_str(), &plan.plan, &Actor::Start.text(), now)
        .map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
    drop(conn);
    step_line(&id, "plan", "ok");
    let (state, error, stop_failed) = hold_at_start(plan, run, &id);
    let conn = steps::record_conn(run.data)?;
    op_end_on(&conn, &id, state, error.as_ref(), steps::now_ms()).map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
    let code = error.as_ref().and_then(|error| error["code"].as_str()).unwrap_or_default();
    let message = error.as_ref().and_then(|error| error["message"].as_str()).unwrap_or_default();
    // The writer of the hold can still live: the start must not open the database a second time in this process (I1 of the
    // review of Task 13). The row is recorded; the next start begins from a new process.
    if stop_failed {
        tracing::error!(operation = %id, code, "operation_done_with_errors: the database of the operation did not stop");
        anyhow::bail!(
            "stop_failed: the database of the change of the base set at start did not stop (operation {id}, {}); the start stops, and the next start finds the change: {message}",
            state.as_str()
        );
    }
    match state {
        OpState::Failed => {
            tracing::error!(operation = %id, code, "operation_failed");
            anyhow::bail!("{code}: the change of the base set at start failed (operation {id}); the database is as it was: {message}")
        }
        OpState::DoneWithErrors => {
            tracing::warn!(operation = %id, code, "operation_done_with_errors: the change of the base set is in the database: {message}");
            Ok(())
        }
        _ => {
            tracing::info!(operation = %id, "base_set_done: the start changed the set of packages");
            Ok(())
        }
    }
}

/// Steps 5 and 6 of the start-time operation `id`: the database with the new schema (ruling 44), and one hold. The end
/// state, its error, and true when the database of the hold did not stop.
fn hold_at_start(plan: &BaseSetPlan, run: &StartRun<'_>, id: &str) -> (OpState, Option<Value>, bool) {
    let app = run.app;
    let opened = (|| {
        let access = backend::access_of(app)?;
        let templates = backend::load_templates(app)?;
        anyhow::Ok((access, backend::open_for_operation(app, run.data, run.auth, run.files, templates)?))
    })();
    let (access, opened) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            step_line(id, "open", "failed");
            return (OpState::Failed, Some(steps::step_error("open_failed", "open", &format!("{error:#}"))), false);
        }
    };
    let next = ferrobase_data::NextGeneration { schema: app.schema.clone(), access: Some(Arc::new(access)) };
    let work = steps::hold_work(run.data, run.step_limit, plan.hold(app), id, run.pool.clone(), opened.store.clone());
    let result = opened.database.operation(work, next, || {});
    let stopped = opened.stop().map_err(|stop| stop.to_string());
    #[cfg(feature = "test-support")]
    let stopped = match super::fault::is(super::fault::OpFault::StopFail) {
        true => stopped.and(Err("the stop failed (test fault)".to_string())),
        false => stopped,
    };
    let (state, error) = steps::end_of_hold(run.data, id, result);
    match stopped {
        Ok(()) => (state, error, false),
        // The database of the hold did not stop: the caller stops the start after the end of the row.
        Err(stop) => {
            tracing::error!(operation = %id, error = %stop, "the database of the operation did not stop");
            let failed = if state == OpState::Done { OpState::DoneWithErrors } else { state };
            (failed, Some(steps::step_error("stop_failed", "migrate", &stop)), true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_ahead_only_when_it_is_above() {
        assert!(ahead("1.0.1", "1.0.0"));
        assert!(!ahead("1.0.0", "1.0.0"));
        assert!(!ahead("1.0.0", "1.0.1"));
        assert!(!ahead("not a version", "1.0.0"));
    }
}
