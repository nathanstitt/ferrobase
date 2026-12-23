//! The steps of an operation with no server (spec 13.2, ruling 25 of plan 4c): (1) the plan, with every refusal, on a
//! read-only open; (2) the record; (3) the build of the server bundle; (4) the memory check and the load of the pool; (5)
//! and (6) in one hold of the writer, the backup and the migration transaction (downs, uninstall clean-up, ups and the
//! record writes). The next start builds the site and releases it.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::Context;
use ferrobase_backup::{copy::SystemPacer, manifest::Kind, target::LocalTarget};
use ferrobase_data::{
    CollectionName, FieldType, PackageName, PackageRow, Peers, Schema,
    grants::Grants,
    package_lock::{LockRow, lock_rows_on, replace_lock_on},
    package_ops::{OpState, new_op_id, op_backup_on, op_begin_on, op_end_on, op_set_on},
};
use ferrobase_js::PoolDataSteps;
use ferrobase_migrate::{LedgerDown, LedgerEntry, OperationWork, PackageMigrations, RunError};
use ferrobase_packages::{
    grants::GrantInput,
    manifest::{CompiledManifest, PackageKind},
    npm::ModulesError,
    plan::{Change, Installed, Plan, PlanInput},
    rust::compile_rust,
    rust_package::RustPackages,
    version::PackageVersion,
};
use serde_json::{Value, json};

#[cfg(feature = "test-support")]
use super::fault::{self, OpFault, TEST_GATE, hold_gate};
use super::{
    npm,
    request::{OpKind, OpOutcome, OpRefused, OpRequest, Spec},
};
use crate::{
    AuthStart, ServerCodeFlags, Settings,
    app::{App, Origin},
    backend::{self, PRE_MIGRATION_KEEP},
    blob_source::FilesBlobSource,
    file_settings::FileSettings,
    npm_settings::NpmSettings,
    npm_source::{NpmPlan, NpmSource},
    seed_run::off_the_workers,
};

/// The most rows that `package ops` lists.
pub const OPS_LIST_LIMIT: u32 = 50;

/// One `info` line for each step (ruling 29).
pub(crate) fn step_line(operation: &str, step: &str, outcome: &str) {
    tracing::info!(operation, step, outcome, "operation_step");
}

/// The error JSON of a failed step (ruling 29).
pub(crate) fn step_error(code: &str, step: &str, message: &str) -> Value {
    json!({ "code": code, "step": step, "message": message })
}

/// What a request changes, with what the steps need of each change.
struct Asked {
    changes: Vec<Change>,
    /// The new rows of `_packages` of origin `operator` (install, upgrade, downgrade), without their schema.
    rows: Vec<PackageRow>,
    /// The packages to uninstall.
    uninstall: Vec<PackageName>,
}

/// The file fields of a package: (collection, field).
type FileFields = Vec<(CollectionName, String)>;

/// What the hold of an uninstall needs of one package: the package, its collections and its file fields.
type Cleanup = (PackageName, Vec<CollectionName>, FileFields);

/// An uninstall, as the stored row and the ledger give it (the files may be gone).
pub(crate) struct Removal {
    package: PackageName,
    collections: Vec<CollectionName>,
    file_fields: FileFields,
    down: LedgerDown,
}

/// The facts of step 1 that the later steps use.
pub(crate) struct Planned {
    pub(crate) plan: Value,
    pub(crate) new_app: App,
    pub(crate) package_config: Arc<ferrobase_js::PackageConfig>,
    /// The `_packages` rows that step 1 read: the hold compares (name, version, origin).
    pub(crate) rows: Vec<(String, String, String)>,
    pub(crate) ledger: Vec<LedgerEntry>,
    pub(crate) downs: Vec<LedgerDown>,
    pub(crate) removals: Vec<Removal>,
    /// The rows of `_packages` of the packages that the operation installs or changes.
    pub(crate) new_rows: Vec<PackageRow>,
    /// The rows of `_packages` that the transaction writes: the new rows of an operator operation, each row of origin
    /// `app` of the new set for a `base_set` operation (ruling 42: never a row of origin `operator`).
    pub(crate) record_rows: Vec<PackageRow>,
    /// The rows of `_packages` of origin `operator` of the new set: the kept ones and the new ones.
    pub(crate) operator: Vec<PackageRow>,
    /// The secret keys of the registry and of the packages of the new set: the auth service of the hold keeps them.
    pub(crate) secret_keys: Vec<String>,
    /// The memory that a loaded idle pool of the new set needs (ruling 23).
    pub(crate) memory_need: u64,
    /// False for a `SIGHUP` operation that changes no data (no change of the set, no migration): it takes no backup set,
    /// and its swap closes only the stale sockets (a ruling of the controller on Task 13). True for each other operation.
    pub(crate) data_change: bool,
    /// The request accepts the data that the downs of a downgrade lose (`--allow-data-loss`). Without it the hold counts the
    /// losses again and refuses any (I2 of the final review).
    pub(crate) allow_data_loss: bool,
    /// The migrations of the new set, read by the plan off the async workers: the hold runs them as its ups.
    pub(crate) migrations: Vec<PackageMigrations>,
    /// The registry, the store and the packuments of an operation with npm work (ruling 17 of plan 4g).
    pub(crate) npm_source: Option<NpmSource>,
    /// The npm part of the plan: the solve, the resolve and the lock rows of the new set.
    pub(crate) npm: Option<NpmPlan>,
    /// The rows of the lockfile that step 1 read: the hold compares them again. `None` for an operation with no npm work.
    pub(crate) lock_expected: Option<Vec<LockRow>>,
}

impl Planned {
    /// The lock rows that the hold of an operation with npm work writes.
    fn lock_change(&self) -> Option<(Vec<LockRow>, Vec<LockRow>)> {
        let expected = self.lock_expected.as_ref()?;
        Some((expected.clone(), npm::lock_rows_of(self.npm.as_ref(), expected)))
    }

    /// The packages that the operation uninstalls.
    pub(crate) fn uninstalled(&self) -> Vec<PackageName> {
        self.removals.iter().map(|removal| removal.package.clone()).collect()
    }

    /// What the hold of the operation needs. It reads no file.
    pub(crate) fn hold(&self) -> HoldPlan {
        let hold =
            HoldPlan::of(&self.rows, &self.ledger, &self.downs, &self.removals, &self.new_app, &self.record_rows, self.migrations.clone());
        let loss_downs = if self.allow_data_loss { Vec::new() } else { self.downs.clone() };
        HoldPlan { backup: self.data_change, loss_downs, lock: self.lock_change(), ..hold }
    }
}

/// What the work of the hold needs (ruling 17): the facts of the plan that it checks again, the downs, the uninstall
/// clean-up, the ups, the shape and the rows of `_packages` that it writes.
pub(crate) struct HoldPlan {
    rows: Vec<(String, String, String)>,
    ledger: Vec<LedgerEntry>,
    downs: Vec<LedgerDown>,
    uninstall: Vec<PackageName>,
    removals: Vec<Cleanup>,
    /// The migrations of the new set, as the plan read them.
    ups: Vec<PackageMigrations>,
    schema: Schema,
    private_tables: BTreeSet<String>,
    record_rows: Vec<PackageRow>,
    /// True when the hold makes the backup set of ruling 15 (each operation that changes data).
    backup: bool,
    /// The downs of a downgrade with no `--allow-data-loss`: the hold counts their losses again, before the backup and the
    /// first write, and refuses the operation when a row is now lost (I2 of the final review). Empty: no check.
    loss_downs: Vec<LedgerDown>,
    /// The lock rows that the plan read and the lock rows that the transaction writes (ruling 17 of plan 4g): the
    /// transaction compares the first with the table and replaces the table with the second. `None`: no npm work.
    lock: Option<(Vec<LockRow>, Vec<LockRow>)>,
}

impl HoldPlan {
    /// The hold of a plan of `app`: the downs of a downgrade first, then the downs of each uninstall. `ups` are the
    /// migrations of `app` that the plan read (the hold reads no file).
    pub(crate) fn of(
        rows: &[(String, String, String)],
        ledger: &[LedgerEntry],
        downs: &[LedgerDown],
        removals: &[Removal],
        app: &App,
        record_rows: &[PackageRow],
        ups: Vec<PackageMigrations>,
    ) -> HoldPlan {
        HoldPlan {
            rows: rows.to_vec(),
            ledger: ledger.to_vec(),
            downs: downs.iter().cloned().chain(removals.iter().map(|removal| removal.down.clone())).collect(),
            uninstall: removals.iter().map(|removal| removal.package.clone()).collect(),
            removals: removals
                .iter()
                .map(|removal| (removal.package.clone(), removal.collections.clone(), removal.file_fields.clone()))
                .collect(),
            ups,
            schema: app.schema.clone(),
            private_tables: backend::private_tables_of(app),
            record_rows: record_rows.to_vec(),
            backup: true,
            loss_downs: Vec::new(),
            lock: None,
        }
    }
}

/// The settings of a data directory as `serve` resolves them (with no database open, or the values of the start).
pub(crate) struct DirSettings {
    pub(crate) server_code: crate::ServerCodeSettings,
    /// The engine counts that the pool of the operation gets: those of the start of `serve`, or a new value for an
    /// operation with no server (ruling 6 of plan 9-0).
    pub(crate) counts: Arc<ferrobase_js::EngineCounts>,
    pub(crate) files: FileSettings,
    /// The timer of the limits of the pool and of the writer.
    pub(crate) timer: Arc<dyn ferrobase_data::HookTimer>,
    pub(crate) layers: ferrobase_config::Layers,
    pub(crate) registry: ferrobase_config::Registry,
    pub(crate) auth: ferrobase_auth::settings::AuthSettings,
    pub(crate) env_values: ferrobase_auth::secrets::EnvValues,
    /// The stop of `serve` (ruling 51 of plan 4c): an npm fetch of the plan and of step 2 ends at it. `None` with no server.
    pub(crate) stop: Option<tokio::sync::watch::Receiver<bool>>,
}

/// The settings of the data directory `data` with the app `app_dir`, as an operation with no server reads them.
///
/// # Errors
/// A setting that does not read or is refused.
pub(crate) fn dir_settings(app_dir: &Path, data: &Path) -> anyhow::Result<DirSettings> {
    dir_settings_with(app_dir, data, Vec::new())
}

/// As [`dir_settings`], with the settings `flags` as flags of the command (a unit test names its registry so).
fn dir_settings_with(app_dir: &Path, data: &Path, mut flags: Vec<(String, String)>) -> anyhow::Result<DirSettings> {
    let registry = crate::serve_settings::registry()?;
    // An operation sends no mail and makes no link: the auth service of the hold needs a public URL, and no answer has it.
    flags.push(("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string()));
    let start = AuthStart { flags, ..AuthStart::default() };
    let layers = crate::serve_settings::layers(data, Some(app_dir), None, &start)?;
    crate::serve_settings::check(&layers, &registry)?;
    let settings = Settings {
        server_code: crate::serve_settings::server_code_of(ServerCodeFlags::default(), &layers, &registry)?,
        files: FileSettings::resolve(&layers, &registry)?,
        ..Settings::default()
    };
    let (auth, env_values) = crate::load_auth_settings(layers.clone(), &registry)?;
    let timer = crate::hook_timer(&settings);
    // An operation with no server is a start of its own: its pool gets counts of its own.
    let counts = ferrobase_js::EngineCounts::new();
    Ok(DirSettings {
        server_code: settings.server_code,
        counts,
        files: settings.files,
        timer,
        layers,
        registry,
        auth,
        env_values,
        stop: None,
    })
}

/// The Rust packages of the binary, with the test seam of [`crate::rust_packages::available`].
fn rust_packages() -> anyhow::Result<RustPackages> {
    Ok(crate::rust_packages::available()?)
}

/// The JSON of the source of a local operator directory (ruling 4).
fn local_source(dir: &Path) -> String {
    json!({ "local": dir.to_string_lossy() }).to_string()
}

/// The directory that the stored row of an operator package names, or `None` for another source.
fn stored_dir(row: &PackageRow) -> Option<PathBuf> {
    let source: Value = serde_json::from_str(&row.source).ok()?;
    source.get("local").and_then(Value::as_str).map(PathBuf::from)
}

/// The manifest of the local operator directory `path` and its canonical path.
async fn local_manifest(app_dir: &Path, path: &Path) -> Result<(CompiledManifest, PathBuf), OpRefused> {
    let dir = off_the_workers(|| path.canonicalize())
        .map_err(|error| OpRefused::new("package_source_gone", format!("the directory {} cannot be read: {error}", path.display())))?;
    let manifest = crate::manifest::load_manifest_at(app_dir, &dir).await.map_err(|error| {
        match error.chain().find_map(|cause| cause.downcast_ref::<ferrobase_packages::manifest::ManifestError>()) {
            Some(failure) => OpRefused::new(failure.code, format!("{}: {}", failure.file, failure.message)),
            None => OpRefused::new("manifest_invalid", format!("{error:#}")),
        }
    })?;
    Ok((manifest, dir))
}

/// The row of `_packages` of a new or changed operator package. Its grants are those of the old row (none for a new
/// package), which `App::load` reads (ruling 34 of plan 4f), until [`plan_step`] sets them with `backend::row_grants`.
fn operator_row(manifest: &CompiledManifest, source: String, old: Option<&PackageRow>) -> Result<PackageRow, OpRefused> {
    let kind = if manifest.kind == PackageKind::Rust { "rust" } else { "js" };
    Ok(PackageRow {
        name: manifest.name.clone(),
        kind: kind.to_string(),
        origin: Origin::Operator.as_str().to_string(),
        version: manifest.version.clone(),
        source,
        manifest: manifest.to_json().map_err(|error| OpRefused::new("plan_internal_error", error.to_string()))?,
        schema: None,
        grants: old.map_or_else(|| "{}".to_string(), |row| row.grants.clone()),
        installed_at: 0,
        updated_at: 0,
    })
}

/// True when the files of the installed package of `row` are gone: a local directory with no manifest, or a Rust package
/// that the binary lacks.
fn files_gone(row: &PackageRow, rust: &RustPackages, data: &Path) -> bool {
    match row.kind.as_str() {
        "rust" => rust.find(&row.name).is_none(),
        _ if npm::npm_of(row).is_some() => {
            !data.join("packages").join("sources").join(&row.name).join(&row.version).join("manifest.ts").is_file()
        }
        _ => stored_dir(row).is_none_or(|dir| !dir.join("manifest.ts").is_file()),
    }
}

/// The asked changes of `request` (rulings 4, 5, 6).
async fn asked(app_dir: &Path, data: &Path, request: &OpRequest, rows: &[PackageRow], rust: &RustPackages) -> Result<Asked, OpRefused> {
    let mut asked = Asked { changes: Vec::new(), rows: Vec::new(), uninstall: Vec::new() };
    for spec in &request.specs {
        let installed = |name: &str| rows.iter().find(|row| row.name == name);
        match (request.kind, spec) {
            // The npm plan gives the changes of an npm install, and of an upgrade or a downgrade of an npm package.
            (_, Spec::Npm(_)) => {}
            (OpKind::Upgrade | OpKind::Downgrade, Spec::Name(name) | Spec::NameAt(name, _))
                if installed(name).is_some_and(|row| npm::npm_of(row).is_some()) => {}
            (OpKind::Uninstall, Spec::Name(name)) => {
                let package = PackageName::parse(name).map_err(|error| OpRefused::new("invalid_spec", error.to_string()))?;
                if let Some(row) = installed(name)
                    && row.origin == Origin::Operator.as_str()
                    && !request.files_gone
                    && files_gone(row, rust, data)
                {
                    return Err(OpRefused::new(
                        "package_source_gone",
                        format!(
                            "the files of the package {name} are gone ({}); run the uninstall again with --files-gone to use the stored record and the ledger only",
                            row.source
                        ),
                    ));
                }
                asked.changes.push(Change::Uninstall(package.clone()));
                asked.uninstall.push(package);
            }
            (OpKind::Uninstall, _) => {
                return Err(OpRefused::new("invalid_spec", "an uninstall names an installed package by its name"));
            }
            (_, Spec::Name(name)) if rust.find(name).is_some() && installed(name).is_none_or(|row| row.kind == "rust") => {
                let decl = rust.find(name).map(|package| package.decl());
                let manifest = decl
                    .map(compile_rust)
                    .transpose()
                    .map_err(|error| OpRefused::new(error.code, error.message))?
                    .ok_or_else(|| OpRefused::new("package_unavailable", format!("{name} is not a Rust package of this binary")))?;
                let source = json!({ "builtin": decl.map(|decl| decl.crate_name) }).to_string();
                asked.rows.push(operator_row(&manifest, source.clone(), installed(&manifest.name))?);
                asked.changes.push(match request.kind {
                    OpKind::Install => Change::Install(manifest, source),
                    OpKind::Downgrade => Change::Downgrade(manifest, source),
                    _ => Change::Upgrade(manifest, source),
                });
            }
            (OpKind::Install, Spec::Name(name) | Spec::NameAt(name, _)) => {
                return Err(OpRefused::new(
                    "package_source_later",
                    format!(
                        "{name} is not a Rust package of this binary; give the path of a local package directory, or `npm:{name}` or `{name}@latest` for the npm package {name}"
                    ),
                ));
            }
            (kind, spec) => {
                let (path, version) = match spec {
                    Spec::Npm(_) => continue,
                    Spec::Local(path) => (path.clone(), None),
                    Spec::Name(name) | Spec::NameAt(name, _) => {
                        let row =
                            installed(name).ok_or_else(|| OpRefused::new("package_not_installed", format!("{name} is not installed")))?;
                        let dir = stored_dir(row).ok_or_else(|| {
                            OpRefused::new(
                                "package_source_later",
                                format!("the source of {name} is {}, which this version cannot read", row.source),
                            )
                        })?;
                        let version = if let Spec::NameAt(_, version) = spec { Some(version.clone()) } else { None };
                        (dir, version)
                    }
                };
                let (manifest, dir) = local_manifest(app_dir, &path).await?;
                if let Some(version) = version
                    && manifest.version != version
                {
                    return Err(OpRefused::new(
                        "downgrade_version_mismatch",
                        format!("the directory {} holds {} {}, not {version}", dir.display(), manifest.name, manifest.version),
                    ));
                }
                let source = local_source(&dir);
                asked.rows.push(operator_row(&manifest, source.clone(), installed(&manifest.name))?);
                asked.changes.push(match kind {
                    OpKind::Install => Change::Install(manifest, source),
                    OpKind::Downgrade => Change::Downgrade(manifest, source),
                    _ => Change::Upgrade(manifest, source),
                });
            }
        }
    }
    Ok(asked)
}

/// The installed packages as the planner reads them.
pub(crate) fn installed_of(rows: &[PackageRow]) -> Result<Vec<Installed>, OpRefused> {
    rows.iter()
        .map(|row| {
            let manifest: CompiledManifest = serde_json::from_str(&row.manifest).map_err(|error| {
                OpRefused::new("plan_internal_error", format!("the stored manifest of {} does not read: {error}", row.name))
            })?;
            let name = PackageName::parse(&row.name).map_err(|error| OpRefused::new("plan_internal_error", error.to_string()))?;
            let grants = Grants::parse(&row.grants).map_err(|error| {
                OpRefused::new("plan_internal_error", format!("the stored grants of {} do not read: {error}", row.name))
            })?;
            Ok(Installed { name, kind: row.kind.clone(), origin: row.origin.clone(), version: row.version.clone(), manifest, grants })
        })
        .collect()
}

/// The name of a file of the ledger without `.sql`, as the plan shows it.
fn stem(name: &str) -> String {
    name.strip_suffix(".sql").unwrap_or(name).to_string()
}

/// The collections and the file fields of the stored schema of `row` (the files may be gone).
fn stored_collections(row: &PackageRow, package: &PackageName) -> Result<(Vec<CollectionName>, FileFields), OpRefused> {
    let Some(json) = &row.schema else { return Ok((Vec::new(), Vec::new())) };
    let internal = |text: String| OpRefused::new("plan_internal_error", text);
    let manifest: CompiledManifest = serde_json::from_str(&row.manifest)
        .map_err(|error| internal(format!("the stored manifest of {} does not read: {error}", row.name)))?;
    let parse = |name: &str| PackageName::parse(name).map_err(|error| internal(error.to_string()));
    let peers = Peers {
        required: manifest.required_peers().into_iter().map(parse).collect::<Result<_, _>>()?,
        optional: manifest.optional_peers.iter().map(|name| parse(name)).collect::<Result<_, _>>()?,
    };
    let schema = Schema::from_compiled_with_peers(package, json, &peers)
        .map_err(|error| internal(format!("the stored schema of {} does not read: {error}", row.name)))?;
    let mut collections = Vec::new();
    let mut file_fields = Vec::new();
    for (name, collection) in &schema.collections {
        collections.push(name.clone());
        for (field, spec) in &collection.fields {
            if matches!(spec.field_type, FieldType::File(_)) {
                file_fields.push((name.clone(), field.clone()));
            }
        }
    }
    Ok((collections, file_fields))
}

/// The indexes of the tables of `owned` that `owned_on` leaves out (the generated `ix_<table>:…` indexes) and the rows of
/// a search table (by its `_docsize` shadow table): the operator sees what the uninstall drops (note M7 of Task 4).
fn removes_json(conn: &rusqlite::Connection, owned: &ferrobase_data::uninstall::Owned) -> rusqlite::Result<Value> {
    let mut indexes = owned.indexes.clone();
    let mut statement =
        conn.prepare("SELECT name FROM sqlite_schema WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL ORDER BY name")?;
    for table in &owned.tables {
        for name in statement.query_map([&table.name], |row| row.get::<_, String>(0))? {
            let name = name?;
            if !indexes.contains(&name) {
                indexes.push(name);
            }
        }
    }
    indexes.sort();
    let rows_of = |name: &str| owned.tables.iter().find(|table| table.name == name).map(|table| table.rows);
    let tables: Vec<Value> = owned
        .tables
        .iter()
        .map(|table| {
            let rows = match rows_of(&format!("{}_docsize", table.name)) {
                Some(documents) if table.rows == 0 => documents,
                _ => table.rows,
            };
            json!({ "name": table.name, "rows": rows })
        })
        .collect();
    Ok(json!({
        "package": owned.package,
        "tables": tables,
        "indexes": indexes,
        "triggers": owned.triggers,
        "coreRows": owned.core_rows,
    }))
}

/// The private tables of the runner's owner check for an uninstalled package: the declared ones of a Rust package that
/// the binary has; for a Rust package whose decl is gone, the `_<package>_` names that are in the database (row 61).
fn private_tables_of_removal(
    conn: &rusqlite::Connection,
    row: &PackageRow,
    package: &PackageName,
    rust: &RustPackages,
) -> Result<Option<BTreeSet<String>>, OpRefused> {
    if row.kind != "rust" {
        return Ok(None);
    }
    if let Some(found) = rust.find(&row.name) {
        return Ok(Some(found.decl().private_tables.iter().map(|table| (*table).to_string()).collect()));
    }
    let names = ferrobase_migrate::leftover_objects(conn, package).map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
    Ok(Some(names.into_iter().filter(|name| name.starts_with('_')).collect()))
}

/// The prefix of a loss line of a down section (the text that `migrate generate` writes).
const LOSS_LINE: &str = "-- This step loses the data of: ";

/// The name of the statement `tokens` when it is exactly `<words…> <name>`: the words of `words`, in order, then one name.
fn statement_name(tokens: &[ferrobase_migrate::lex::Token<'_>], words: &[&str]) -> Option<String> {
    let (last, head) = tokens.split_last()?;
    if head.len() != words.len() || !head.iter().zip(words).all(|(token, word)| token.is_word(word)) {
        return None;
    }
    last.name()
}

/// The tables of `section` that a `DROP TABLE` drops only as the generated rebuild of a table: the statement before the
/// drop is `INSERT INTO <new> … SELECT … FROM <table>`, and the statement after it is exactly `ALTER TABLE <new> RENAME
/// TO <table>`, with the same `<new>`. The copy keeps the rows. A table that any other `DROP TABLE` drops is not in the
/// set: a hand-written drop, or a drop next to a comment with the same text, is a loss.
fn rebuilt_only(section: &str) -> Result<BTreeSet<String>, String> {
    use ferrobase_migrate::lex::TokenKind;
    let tokens = ferrobase_migrate::lex::tokenize(section).map_err(|error| error.to_string())?;
    let statements: Vec<&[ferrobase_migrate::lex::Token<'_>]> =
        tokens.split(|token| token.kind == TokenKind::Semicolon).filter(|statement| !statement.is_empty()).collect();
    let (mut rebuilt, mut dropped) = (BTreeSet::new(), BTreeSet::new());
    for (index, statement) in statements.iter().enumerate() {
        let Some(table) =
            statement_name(statement, &["DROP", "TABLE"]).or_else(|| statement_name(statement, &["DROP", "TABLE", "IF", "EXISTS"]))
        else {
            continue;
        };
        let copy = index.checked_sub(1).and_then(|before| statements.get(before)).and_then(|before| {
            let into = before.len() > 4 && before[0].is_word("INSERT") && before[1].is_word("INTO");
            let from =
                before.len() >= 2 && before[before.len() - 2].is_word("FROM") && before[before.len() - 1].name().as_ref() == Some(&table);
            let select = before.iter().any(|token| token.is_word("SELECT"));
            (into && from && select).then(|| before[2].name()).flatten()
        });
        let renamed = statements.get(index + 1).and_then(|after| {
            let shape = after.len() == 6 && after[0].is_word("ALTER") && after[1].is_word("TABLE") && after[3].is_word("RENAME");
            (shape && after[4].is_word("TO") && after[5].name().as_ref() == Some(&table)).then(|| after[2].name()).flatten()
        });
        match (copy, renamed) {
            (Some(new), Some(again)) if new == again => rebuilt.insert(table),
            _ => dropped.insert(table),
        };
    }
    Ok(rebuilt.difference(&dropped).cloned().collect())
}

/// The losses of a stored down section that need the permission of spec 8.4: each loss of [`ferrobase_migrate::down_losses`]
/// but the whole-table loss of a table that the section drops only as a generated rebuild ([`rebuilt_only`]) and that no
/// loss line names whole.
fn counted_losses(section: &str) -> Result<Vec<ferrobase_migrate::Loss>, String> {
    let losses = ferrobase_migrate::down_losses(section).map_err(|error| error.to_string())?;
    let rebuilt = rebuilt_only(section)?;
    let declared: BTreeSet<&str> = section
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix(LOSS_LINE))
        .flat_map(|list| list.split(',').map(str::trim))
        .filter(|item| !item.contains('.'))
        .collect();
    Ok(losses
        .into_iter()
        .filter(|loss| loss.column.is_some() || !rebuilt.contains(&loss.table) || declared.contains(loss.table.as_str()))
        .collect())
}

/// The losses of the downs of a downgrade, with the rows of their tables ([`counted_losses`]).
fn losses_of(conn: &rusqlite::Connection, ledger: &[LedgerEntry], downs: &[LedgerDown]) -> Result<Vec<Value>, OpRefused> {
    let mut found = Vec::new();
    for down in downs {
        for name in &down.names {
            let Some(row) = ledger.iter().find(|row| row.package == down.package.as_str() && row.name == *name) else { continue };
            let Some(section) = &row.down else { continue };
            let losses = counted_losses(section)
                .map_err(|error| OpRefused::new("migration_parse", format!("the down of {}/{}: {error}", row.package, row.name)))?;
            for loss in &losses {
                let rows = ferrobase_data::uninstall::count_rows_on(conn, &down.package, &loss.table)
                    .map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
                found.push(
                    json!({ "package": row.package, "file": stem(&row.name), "table": loss.table, "column": loss.column, "rows": rows }),
                );
            }
        }
    }
    Ok(found)
}

/// The text of each loss of `losses` (the `dataLoss` of a plan) that has rows: `table (n rows)` or `table.column (n rows)`.
fn lost_texts(losses: &[Value]) -> Vec<String> {
    losses
        .iter()
        .filter(|loss| loss["rows"].as_u64().unwrap_or(0) > 0)
        .map(|loss| match loss["column"].as_str() {
            Some(column) => format!("{}.{column} ({} rows)", loss["table"].as_str().unwrap_or_default(), loss["rows"]),
            None => format!("{} ({} rows)", loss["table"].as_str().unwrap_or_default(), loss["rows"]),
        })
        .collect()
}

/// The losses of `downs` that have rows on `conn` now, as [`lost_texts`] gives them. Reads only.
fn lost_rows(conn: &rusqlite::Connection, ledger: &[LedgerEntry], downs: &[LedgerDown]) -> Result<Vec<String>, OpRefused> {
    if downs.is_empty() {
        return Ok(Vec::new());
    }
    Ok(lost_texts(&losses_of(conn, ledger, downs)?))
}

/// The migrations of the downgraded package `name` in the new set. There is no fallback: an empty list of files would
/// reverse every applied file of the package (or of core).
fn older_migrations(migrations: &[PackageMigrations], name: &str) -> Result<PackageMigrations, OpRefused> {
    migrations
        .iter()
        .find(|package| package.package.as_str() == name)
        .cloned()
        .ok_or_else(|| OpRefused::new("plan_internal_error", format!("the new set has no migrations of the downgraded package {name:?}")))
}

/// When the memory check of ruling 23 runs: in step 1 (with no server), or in step 4 of a live operation, after the row
/// is written (the check runs once for each operation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryCheck {
    /// In the plan: a refusal writes nothing.
    InPlan,
    /// In step 4: the caller checks.
    AtLoad,
}

/// The end of an operation with npm work: the trim of the store, the module tree and the links (ruling 17 of plan 4g). A
/// failure here is a line of the log: the operation has its end state already.
pub(crate) fn trim_after(app_dir: &Path, data: &Path) {
    if let Err(error) = off_the_workers(|| npm::trim_npm(data, app_dir)) {
        tracing::warn!(error = %format!("{error:#}"), "npm_trim_failed: the store and the module tree were not trimmed");
    }
}

/// The source of the registries of an operation: the settings of the data directory, and the tokens (ruling 14).
fn open_npm_source(app_dir: &Path, data: &Path, dir: &DirSettings) -> Result<NpmSource, OpRefused> {
    let settings = npm_settings(data, dir).map_err(|error| OpRefused::of_text(&format!("{error:#}"), "invalid_config"))?;
    let source = NpmSource::new(data, app_dir, settings).map_err(|error| OpRefused::new("plan_internal_error", format!("{error:#}")))?;
    if let Some(stop) = &dir.stop {
        source.stop_at(stop.clone());
    }
    Ok(source)
}

/// The npm settings of the data directory `data` with the settings `dir` (ruling 14 of plan 4g).
///
/// # Errors
/// The stored secrets cannot be read, or a setting is refused.
pub(crate) fn npm_settings(data: &Path, dir: &DirSettings) -> anyhow::Result<NpmSettings> {
    crate::npm_source::settings_of(data, &dir.layers, &dir.registry, &dir.env_values, dir.server_code.fetch_allow_cidr.clone())
}

/// Step 1: the plan on a read-only open, with every refusal (ruling 25). `rust` is the Rust packages of the binary. An
/// operation with npm work ends with the trim after a refusal and after a dry run (ruling 18 of plan 4g); after a run that
/// goes on, `run_direct` trims at its end.
pub(crate) async fn plan_step(
    app_dir: &Path,
    data: &Path,
    request: &OpRequest,
    dir: &mut DirSettings,
    rust: RustPackages,
    memory: MemoryCheck,
) -> Result<Planned, OpRefused> {
    // The guard is made before the plan: a future that is dropped in the plan (a request whose client is gone, a task that
    // is cancelled) trims too, as a refusal and a dry run do.
    let mut trim = PlanTrim { app_dir, data, with_npm: false, goes_on: false };
    let planned = plan_inner(app_dir, data, request, dir, rust, memory, &mut trim.with_npm).await;
    trim.goes_on = planned.is_ok() && !request.dry_run;
    planned
}

/// The trim at the end of a plan with npm work, also when the future of the plan is dropped. After a plan that goes on, the
/// run trims at its end (`run_direct`, the `RunGuard` of a live operation), so the guard does nothing then.
struct PlanTrim<'a> {
    app_dir: &'a Path,
    data: &'a Path,
    /// True when the plan read npm (set by the plan before its first fetch).
    with_npm: bool,
    /// True when the plan ended well and the request is not a dry run.
    goes_on: bool,
}

impl Drop for PlanTrim<'_> {
    fn drop(&mut self) {
        if self.with_npm && !self.goes_on {
            trim_after(self.app_dir, self.data);
        }
    }
}

/// Refuses an operation that installs or changes a package whose `routeMemoryMb` is above `--call-memory-max-mb`
/// (`maximum`, in MiB), with `route_memory_above_maximum` (ruling 16 of user-sql-read). A package that the operation does
/// not change keeps its value: the start cuts it to the maximum.
fn refuse_route_memory_above_maximum(app: &App, changed: &BTreeSet<&str>, maximum: usize) -> Result<(), OpRefused> {
    let above: Vec<String> = app
        .packages
        .iter()
        .filter(|package| changed.contains(package.name.as_str()))
        .filter_map(|package| {
            let asked = package.manifest.route_memory_mb?;
            (usize::try_from(asked).unwrap_or(usize::MAX) > maximum).then(|| format!("{}: routeMemoryMb {asked}", package.name))
        })
        .collect();
    if above.is_empty() {
        return Ok(());
    }
    Err(OpRefused {
        code: "route_memory_above_maximum".to_string(),
        message: format!(
            "the operation gives {} more memory for the calls of its routes than --call-memory-max-mb ({maximum}) allows",
            above.join(", ")
        ),
        details: above,
    })
}

#[expect(clippy::too_many_lines, reason = "the steps of the plan, in the order of ruling 25")]
async fn plan_inner(
    app_dir: &Path,
    data: &Path,
    request: &OpRequest,
    dir: &mut DirSettings,
    rust: RustPackages,
    memory: MemoryCheck,
    with_npm: &mut bool,
) -> Result<Planned, OpRefused> {
    let internal = |error: anyhow::Error| OpRefused::new("plan_internal_error", format!("{error:#}"));
    #[cfg(feature = "test-support")]
    if fault::is(OpFault::Plan) {
        return Err(OpRefused::new("plan_failed", "the plan failed (test fault)"));
    }
    let (rows, ledger) = off_the_workers(|| {
        let conn = super::record::read_only(data).map_err(internal)?.ok_or_else(|| {
            OpRefused::new("no_database", format!("the data directory {} has no database: start `ferrobase serve` once", data.display()))
        })?;
        // A ledger of an older Ferrobase (its built-in package was named `core`) is refused in the plan: the operation row,
        // the fetch, the build and the open of the run all come before the runner's own check.
        ferrobase_migrate::refuse_old_builtin_ledger(&conn).map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
        let rows = ferrobase_data::packages::rows_on(&conn).map_err(|error| internal(error.into()))?;
        let ledger = ferrobase_migrate::ledger(&conn).map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
        Ok::<_, OpRefused>((rows, ledger))
    })?;
    let mut asked = asked(app_dir, data, request, &rows, &rust).await?;
    let mut npm_work: Option<(NpmSource, Option<NpmPlan>)> = None;
    // On a running server the caller holds the one-run mutex from here to the trim (rulings 17 and 18 of plan 4g), also for
    // a dry run; the hold compares the lock rows that the plan read (`NpmPlan::locked`) with the table.
    if npm::involves_npm(request, &rows) {
        let source = off_the_workers(|| open_npm_source(app_dir, data, dir))?;
        *with_npm = true;
        // The packages of the command from another source are in the new set of the solve (a peer of either side).
        let mut other = npm::OtherChanges::default();
        for change in &asked.changes {
            match change {
                Change::Install(manifest, _) | Change::Upgrade(manifest, _) | Change::Downgrade(manifest, _) => {
                    other.manifests.push(manifest.clone());
                }
                Change::Uninstall(name) => other.uninstalled.push(name.clone()),
            }
        }
        let plan = npm::plan_npm(&source, request, &rows, &rust, &other).await.map_err(|refusal| npm::refused_of(&refusal))?;
        npm_work = Some((source, plan));
    }
    if let Some((_, Some(plan))) = &npm_work {
        npm_changes(&mut asked, plan, request.kind, &rows, &rust)?;
    }
    let installed = installed_of(&rows)?;
    let binary = PackageVersion::parse(env!("CARGO_PKG_VERSION")).map_err(|error| internal(anyhow::anyhow!("{error}")))?;
    let input = PlanInput {
        kind: request.kind.change_kind(),
        installed: &installed,
        changes: &asked.changes,
        binary: &binary,
        operator: true,
        grants: GrantInput { given: &request.grants, all: request.grant_all },
    };
    let mut plan: Plan = ferrobase_packages::plan::plan(&input).map_err(|refusal| OpRefused {
        code: refusal.code.to_string(),
        message: refusal.details.join("; "),
        details: refusal.details,
    })?;
    plan.npm = npm_work.as_ref().and_then(|(_, found)| found.as_ref()).map(|found| found.json.clone());
    // A dry run shows each missing grant in its plan; any other run stops here, before the record, the build and the
    // backup (ruling 11 of plan 4f).
    let missing = plan.missing_grants();
    if !request.dry_run && !missing.is_empty() {
        return Err(OpRefused {
            code: "grant_missing".to_string(),
            message: format!(
                "the operation needs a grant of {}; give --grant <package>:<capability> for each, or --grant-all",
                missing.join(", ")
            ),
            details: missing,
        });
    }
    // The role bounds of each `sessions` ask of a changed package, also in a dry run: no grant can make it valid.
    let invalid: Vec<String> = asked
        .changes
        .iter()
        .filter_map(|change| match change {
            Change::Install(manifest, _) | Change::Upgrade(manifest, _) | Change::Downgrade(manifest, _) => Some(manifest),
            Change::Uninstall(_) => None,
        })
        .filter_map(|manifest| {
            let sessions = manifest.capabilities.sessions.as_ref()?;
            let text = sessions.role_problem(&dir.auth.roles, &dir.auth.manager_roles, &dir.auth.first_role)?;
            Some(format!("{}: {text}", manifest.name))
        })
        .collect();
    if !invalid.is_empty() {
        return Err(OpRefused { code: "grant_invalid".to_string(), message: invalid.join("; "), details: invalid });
    }

    // The new set: the operator rows that stay, with the changed ones in their place.
    let changed: BTreeSet<&str> =
        asked.rows.iter().map(|row| row.name.as_str()).chain(asked.uninstall.iter().map(PackageName::as_str)).collect();
    let mut operator: Vec<PackageRow> =
        rows.iter().filter(|row| row.origin == Origin::Operator.as_str() && !changed.contains(row.name.as_str())).cloned().collect();
    operator.extend(asked.rows.iter().cloned());
    // The package directory of a new npm package: its files alone, so that its manifest, schema and migrations load.
    if let Some((source, Some(found))) = &npm_work {
        off_the_workers(|| npm::scratch_npm(source, found)).map_err(|error| {
            OpRefused::new("plan_internal_error", format!("the module tree of the new packages cannot be made: {error:#}"))
        })?;
    }
    let mut new_app = App::load_in(app_dir, data, &dir.auth.manager_roles, rust.clone(), &operator)
        .await
        .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "app_invalid"))?;
    // The bundle of the new set carries the grants after the operation (ruling 33 of plan 4f).
    new_app.set_grants(&plan.new_grants);
    // The grants in force of the whole new set, the packages of the app with them.
    new_app.check_session_grants(&dir.auth).map_err(|message| OpRefused::with_detail("grant_invalid", message))?;
    refuse_route_memory_above_maximum(&new_app, &changed, dir.server_code.call_memory_max_mb)?;
    crate::rust_runtime::check_paths(&new_app).map_err(|error| OpRefused::of_text(&format!("{error:#}"), "path_conflict"))?;
    let package_settings = crate::package_settings::resolve_package_settings(&new_app, &dir.layers, &mut dir.registry)
        .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "package_setting_invalid"))?;
    // The reads of the migration files and of the database (and the `dbstat` counts, which read each page of a table)
    // block: off the async workers.
    type Read = (Vec<PackageMigrations>, Vec<LedgerDown>, Vec<Removal>, u64);
    let (migrations, downs, removals, memory_need) = off_the_workers(|| -> Result<Read, OpRefused> {
        let migrations = backend::migrations_of(&new_app).map_err(internal)?;
        let conn =
            super::record::read_only(data).map_err(internal)?.ok_or_else(|| OpRefused::new("no_database", "the database is gone"))?;
        let downgraded: Vec<&str> = asked
            .changes
            .iter()
            .filter_map(|change| match change {
                Change::Downgrade(manifest, _) => Some(manifest.name.as_str()),
                _ => None,
            })
            .collect();
        let (downs, removals) = downs_and_removals(&conn, &ledger, &rows, &migrations, &downgraded, &asked.uninstall, &rust)?;
        fill_plan(&conn, &mut plan, &ledger, &migrations, &downs, &removals)?;
        let lost = lost_texts(&plan.data_loss);
        if !lost.is_empty() && !request.allow_data_loss {
            return Err(OpRefused {
                code: "data_loss_needs_permission".to_string(),
                message: format!(
                    "the downs lose the data of {}; give --allow-data-loss to accept it (the backup keeps it)",
                    lost.join(", ")
                ),
                details: lost,
            });
        }

        // The memory of a loaded idle pool of the new set (ruling 23), once for each operation.
        let pool_settings =
            new_app.pool_settings(dir.server_code.pool(&new_app), package_settings.config.clone(), &dir.counts).map_err(internal)?;
        let need = crate::memory::pool_need_bytes(&pool_settings);
        let free = free_memory();
        plan.memory = Some(json!({ "need": need, "free": free }));
        if memory == MemoryCheck::InPlan {
            memory_check(request, need, free)?;
        }
        Ok((migrations, downs, removals, need))
    })?;

    let mut new_rows = asked.rows;
    for row in &mut new_rows {
        row.schema = new_app.compiled.iter().find(|(owner, _)| *owner == row.name).map(|(_, json)| json.clone());
        let package = new_app
            .packages
            .iter()
            .find(|package| package.name.as_str() == row.name)
            .ok_or_else(|| OpRefused::new("plan_internal_error", format!("the new set has no package {}", row.name)))?;
        row.grants = backend::row_grants(package, None, plan.new_grants.get(&row.name))
            .map_err(|error| OpRefused::of_text(&format!("{error:#}"), "plan_internal_error"))?;
    }
    let record_rows = new_rows.clone();
    let plan = serde_json::to_value(&plan).map_err(|error| internal(error.into()))?;
    let rows = rows.iter().map(|row| (row.name.clone(), row.version.clone(), row.origin.clone())).collect();
    let mut secret_keys: Vec<String> = dir.registry.secret_keys().map(String::from).collect();
    secret_keys.extend(package_settings.secret_keys);
    // The operator rows of the new set, with the schema of each new row.
    let operator = operator.into_iter().map(|row| new_rows.iter().find(|new| new.name == row.name).cloned().unwrap_or(row)).collect();
    // The rows that the resolve used, not a second read: the hold compares these with the table.
    let lock_expected = npm_work.as_ref().and_then(|(_, found)| found.as_ref()).map(|found| found.locked.clone());
    let (npm_source, npm_plan) = match npm_work {
        Some((source, found)) => (Some(source), found),
        None => (None, None),
    };
    Ok(Planned {
        plan,
        new_app,
        package_config: package_settings.config,
        rows,
        ledger,
        downs,
        removals,
        new_rows,
        record_rows,
        operator,
        secret_keys,
        memory_need,
        data_change: true,
        allow_data_loss: request.allow_data_loss,
        migrations,
        npm_source,
        npm: npm_plan,
        lock_expected,
    })
}

/// Adds the changes and the new rows of the npm plan to `asked`: an install, an upgrade or a downgrade for each package
/// that the solve chose (a package that is not installed yet is an install, a missing peer included), and an install for
/// each Rust package of the binary that a chosen version needs.
fn npm_changes(asked: &mut Asked, plan: &NpmPlan, kind: OpKind, rows: &[PackageRow], rust: &RustPackages) -> Result<(), OpRefused> {
    let internal = |text: String| OpRefused::new("plan_internal_error", text);
    let sources = npm::changes_of(plan);
    for chosen in &plan.chosen {
        let name = chosen.package.as_str();
        let (manifest, source) = sources.get(name).cloned().ok_or_else(|| internal(format!("the npm plan has no source of {name}")))?;
        let old = rows.iter().find(|row| row.name == name);
        asked.rows.push(operator_row(&manifest, source.clone(), old)?);
        asked.changes.push(match (old, kind) {
            (Some(_), OpKind::Downgrade) => Change::Downgrade(manifest, source),
            (Some(_), _) => Change::Upgrade(manifest, source),
            (None, _) => Change::Install(manifest, source),
        });
    }
    for (name, _) in &plan.rust {
        let decl = rust
            .find(name.as_str())
            .map(|package| package.decl())
            .ok_or_else(|| internal(format!("{name} is not a Rust package of this binary")))?;
        let manifest = compile_rust(decl).map_err(|error| OpRefused::new(error.code, error.message))?;
        let source = json!({ "builtin": decl.crate_name }).to_string();
        asked.rows.push(operator_row(&manifest, source.clone(), None)?);
        asked.changes.push(Change::Install(manifest, source));
    }
    Ok(())
}

/// The downs of the downgrades of the packages `downgraded` (back to the files of the older version in `migrations`) and
/// the removals of the packages `uninstall` (a down of every applied file, SQL only), with each refusal of step 1:
/// `downgrade_diverged`, `uninstall_needs_down`, `no_down` and `irreversible_migration`. Reads only.
pub(crate) fn downs_and_removals(
    conn: &rusqlite::Connection,
    ledger: &[LedgerEntry],
    rows: &[PackageRow],
    migrations: &[PackageMigrations],
    downgraded: &[&str],
    uninstall: &[PackageName],
    rust: &RustPackages,
) -> Result<(Vec<LedgerDown>, Vec<Removal>), OpRefused> {
    // The downs: a downgrade goes back to the files of the older version; an uninstall is a down of every applied file.
    let mut downs = Vec::new();
    for name in downgraded {
        let older = older_migrations(migrations, name)?;
        let names = ferrobase_migrate::downgrade_downs(ledger, &older).map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
        if !names.is_empty() {
            downs.push(LedgerDown { package: older.package.clone(), names, sql_only: false, private_tables: older.private_tables.clone() });
        }
    }
    let mut removals = Vec::new();
    for package in uninstall {
        let Some(row) = rows.iter().find(|row| row.name == package.as_str()) else { continue };
        let no_down = ferrobase_migrate::files_with_no_down(ledger, package);
        if !no_down.is_empty() {
            return Err(OpRefused {
                code: "uninstall_needs_down".to_string(),
                message: format!(
                    "the package {package} has applied migrations with no down section ({}), so it cannot be uninstalled; nothing was changed",
                    no_down.join(", ")
                ),
                details: no_down,
            });
        }
        let mut names: Vec<String> =
            ledger.iter().filter(|entry| entry.package == package.as_str()).map(|entry| entry.name.clone()).collect();
        names.sort();
        names.reverse();
        let (collections, file_fields) = stored_collections(row, package)?;
        let private_tables = private_tables_of_removal(conn, row, package, rust)?;
        let down = LedgerDown { package: package.clone(), names, sql_only: true, private_tables };
        removals.push(Removal { package: package.clone(), collections, file_fields, down });
    }
    // Each down of a downgrade must be reversible from the ledger, before any write.
    for down in &downs {
        for name in &down.names {
            let Some(entry) = ledger.iter().find(|entry| entry.package == down.package.as_str() && entry.name == *name) else {
                continue;
            };
            if entry.down.is_none() {
                let error = RunError::NoDown { package: down.package.clone(), file: name.clone() };
                return Err(OpRefused::new(error.code(), error.to_string()));
            }
            if entry.data_step && entry.down_step.is_none() {
                let error = RunError::Irreversible { package: down.package.clone(), name: name.clone() };
                return Err(OpRefused::new(error.code(), error.to_string()));
            }
        }
    }
    Ok((downs, removals))
}

/// Fills the `down`, `up`, `removes` and `dataLoss` of `plan` (ruling 24) from the ledger, the migrations of the new set,
/// the downs and the removals. Reads only (the `dbstat` counts read each page of a table).
pub(crate) fn fill_plan(
    conn: &rusqlite::Connection,
    plan: &mut Plan,
    ledger: &[LedgerEntry],
    migrations: &[PackageMigrations],
    downs: &[LedgerDown],
    removals: &[Removal],
) -> Result<(), OpRefused> {
    let all_downs: Vec<&LedgerDown> = downs.iter().chain(removals.iter().map(|removal| &removal.down)).collect();
    plan.down = all_downs.iter().flat_map(|down| down.names.iter().map(|name| (down.package.to_string(), stem(name)))).collect();

    // The ups: the files of the new set that the ledger lacks after the downs.
    let downed: BTreeSet<(String, String)> =
        all_downs.iter().flat_map(|down| down.names.iter().map(|name| (down.package.to_string(), name.clone()))).collect();
    let applied: BTreeSet<(String, String)> =
        ledger.iter().map(|entry| (entry.package.clone(), entry.name.clone())).filter(|key| !downed.contains(key)).collect();
    plan.up = migrations
        .iter()
        .flat_map(|package| package.files.iter().map(|file| (package.package.to_string(), file.name.clone())))
        .filter(|key| !applied.contains(key))
        .map(|(package, name)| (package, stem(&name)))
        .collect();

    for removal in removals {
        let owned = ferrobase_data::uninstall::owned_on(conn, &removal.package, &removal.collections)
            .map_err(|error| OpRefused::new(error.code(), error.to_string()))?;
        plan.removes.push(removes_json(conn, &owned).map_err(|error| OpRefused::new("plan_internal_error", error.to_string()))?);
    }
    plan.data_loss = losses_of(conn, ledger, downs)?;
    Ok(())
}

/// The free memory now (ruling 23); with the test fault `memory`, none.
pub(crate) fn free_memory() -> Option<u64> {
    #[cfg(feature = "test-support")]
    if fault::is(OpFault::Memory) {
        return Some(0);
    }
    crate::memory::available_bytes()
}

/// The memory check of ruling 23, or its `warn` line with `--skip-memory-check`.
pub(crate) fn memory_check(request: &OpRequest, need: u64, free: Option<u64>) -> Result<(), OpRefused> {
    if request.skip_memory_check {
        tracing::warn!(need, "memory_check_skipped: --skip-memory-check; the operation does not compare the memory that it needs");
        return Ok(());
    }
    crate::memory::check_memory(need, free).map_err(|text| OpRefused::of_text(&text, "not_enough_memory"))
}

/// The `_package_ops` step of the operation `id`, written outside the hold.
fn set_step(data: &Path, id: &str, step: &str) -> anyhow::Result<()> {
    op_set_on(&record_conn(data)?, id, OpState::Running, step).map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))
}

/// Step 3: the server bundle of the new set, built into `ops_dir` (ruling 20).
async fn build_step(planned: &Planned, id: &str, ops_dir: &Path) -> Result<ferrobase_js::Bundle, (String, String)> {
    use std::os::unix::fs::PermissionsExt as _;
    let failed = |code: &str, error: String| (code.to_string(), error);
    #[cfg(feature = "test-support")]
    if fault::is(OpFault::Build) {
        return Err(failed("build_failed", "the build failed (test fault)".to_string()));
    }
    let app = &planned.new_app;
    let fields_modules = crate::types_command::fields_modules(app).map_err(|error| failed("build_failed", format!("{error:#}")))?;
    let app_argument = app.dir.to_string_lossy().into_owned();
    let (server, _) = backend::build_server_bundle(app, &fields_modules, &app_argument).await;
    let server = server.map_err(|error| failed("build_failed", error.to_string()))?;
    // The writes of the build output block: off the async workers.
    let write = || -> std::io::Result<()> {
        let server_dir = ops_dir.join("server");
        std::fs::create_dir_all(&server_dir)?;
        // `<data>/packages`, `ops/`, `ops/<id>/` and `server/`: private to the user, as the rest of the data directory.
        let parents = ops_dir.parent().into_iter().chain(ops_dir.parent().and_then(Path::parent));
        for dir in parents.chain([ops_dir, server_dir.as_path()]) {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        for module in &server.modules {
            // The name of a module is a relative path that the build made: its parts are joined one by one.
            let name = module.file.replace('/', "_");
            std::fs::write(server_dir.join(&name), &module.code)?;
        }
        for step in &server.step_modules {
            std::fs::write(server_dir.join(format!("step_{}.js", step.key.replace('/', "_"))), &step.code)?;
        }
        Ok(())
    };
    off_the_workers(write)
        .map_err(|error| failed("build_failed", format!("the build output cannot be written in {}: {error}", ops_dir.display())))?;
    backend::bundle_of(app, &server, id).map_err(|error| failed("build_failed", format!("{error:#}")))
}

/// The hashes of the blobs of the files that the uninstall of `removal` forgets: the files of its file fields and each
/// other file that a collection of the package references.
fn removal_blobs(conn: &rusqlite::Connection, removal: &Cleanup) -> rusqlite::Result<BTreeSet<String>> {
    let (_, collections, file_fields) = removal;
    let mut hashes: BTreeSet<String> =
        ferrobase_data::uninstall::file_blobs_on(conn, file_fields)?.into_iter().map(|(_, hash)| hash).collect();
    let mut statement =
        conn.prepare("SELECT f.hash FROM _file_refs r JOIN _files f ON f.id = r.file WHERE r.collection = ?1 ORDER BY f.hash")?;
    for collection in collections {
        for hash in statement.query_map([collection.to_string()], |row| row.get::<_, String>(0))? {
            hashes.insert(hash?);
        }
    }
    Ok(hashes)
}

/// The backup set of step 5 (ruling 15): the database, and the blob of each file that the uninstall forgets, written to
/// `root` and pruned to [`PRE_MIGRATION_KEEP`]. Gives `{root, set}`.
fn backup_set(conn: &rusqlite::Connection, root: &Path, removals: &[Cleanup], source: &FilesBlobSource, now: i64) -> Result<Value, String> {
    let mut blobs = BTreeSet::new();
    for removal in removals {
        blobs.extend(removal_blobs(conn, removal).map_err(|error| error.to_string())?);
    }
    let blobs: Vec<String> = blobs.into_iter().collect();
    let owner = ferrobase_data::ensure_backup_owner_id(conn).map_err(|error| error.to_string())?;
    let target = LocalTarget::open(root).map_err(|error| error.code().to_string())?;
    let report = target
        .write_db_set_with_blobs_blocking(
            conn,
            &owner,
            now,
            Kind::PreMigration,
            env!("CARGO_PKG_VERSION"),
            &blobs,
            source,
            &AtomicBool::new(false),
            &SystemPacer,
        )
        .map_err(|error| error.code().to_string())?;
    target.prune_blocking(PRE_MIGRATION_KEEP, Some(&report.set), &owner).map_err(|error| error.code().to_string())?;
    Ok(json!({ "root": root.to_string_lossy(), "set": report.set.as_str() }))
}

/// The code and the text of an error of the migration transaction.
fn run_error_parts(error: &RunError) -> (String, String) {
    match error {
        RunError::Also(text) => match text.split_once(": ") {
            Some((code, message)) => (code.to_string(), message.to_string()),
            None => (text.clone(), error.to_string()),
        },
        other => (other.code().to_string(), other.to_string()),
    }
}

/// Steps 3 to 6 of an operation that has its row: the end state and the error JSON.
async fn run_started(data: &Path, dir: &DirSettings, planned: &Planned, id: &str, ops_dir: &Path) -> (OpState, Option<Value>) {
    let failed = |code: &str, step: &str, message: String| {
        step_line(id, step, "failed");
        (OpState::Failed, Some(step_error(code, step, &message)))
    };
    let record = |step: &str| off_the_workers(|| set_step(data, id, step)).map_err(|error| format!("{error:#}"));
    // Step 2 of an npm operation: the tarball of each new lock row goes in the store (ruling 17 of plan 4g).
    if let (Some(source), Some(npm_plan)) = (&planned.npm_source, &planned.npm) {
        if let Err(message) = record("fetch") {
            return failed("storage", "fetch", message);
        }
        if let Err(refused) = npm::fetch_npm(source, npm_plan).await {
            return failed(&refused.code, "fetch", refused.message);
        }
        step_line(id, "fetch", "ok");
    }
    if let Err(message) = record("build") {
        return failed("storage", "build", message);
    }
    if let (Some(source), Some(npm_plan)) = (&planned.npm_source, &planned.npm)
        && let Err(error) = npm::build_npm(source, npm_plan).await
    {
        return failed("build_failed", "build", format!("{error:#}"));
    }
    let bundle = match build_step(planned, id, ops_dir).await {
        Ok(bundle) => bundle,
        Err((code, message)) => return failed(&code, "build", message),
    };
    step_line(id, "build", "ok");
    #[cfg(feature = "test-support")]
    if fault::is(OpFault::PanicAfterBuild) {
        std::panic::panic_any("the operation panics after its build (test fault)");
    }

    // Step 4: the load of the pool of the new set (the memory check ran in step 1, once).
    if let Err(message) = record("load") {
        return failed("storage", "load", message);
    }
    #[cfg(feature = "test-support")]
    if fault::is(OpFault::Load) {
        return failed("load_failed", "load", "the load failed (test fault)".to_string());
    }
    let app = &planned.new_app;
    let pool = async {
        let settings = app.pool_settings(dir.server_code.pool(app), planned.package_config.clone(), &dir.counts)?;
        backend::start_pool(bundle, app.schema.clone(), settings, dir.timer.clone()).await
    };
    let pool = match pool.await {
        Ok(pool) => pool,
        Err(error) => return failed("load_failed", "load", format!("{error:#}")),
    };
    step_line(id, "load", "ok");

    // Steps 5 and 6: the database with the new schema (ruling 44), and one hold of the writer.
    let opened = off_the_workers(|| {
        let access = backend::access_of(app)?;
        let templates = backend::load_templates(app)?;
        let auth = crate::seed_run::auth_inputs_of(data, dir.auth.clone(), dir.env_values.clone(), planned.secret_keys.clone())?;
        anyhow::Ok((access, backend::open_for_operation(app, data, &auth, &dir.files, templates)?))
    });
    let (access, opened) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ferrobase_log::spawn_blocking(move || drop(pool)).await;
            return failed("open_failed", "open", format!("{error:#}"));
        }
    };
    let next = ferrobase_data::NextGeneration { schema: app.schema.clone(), access: Some(Arc::new(access)) };
    let work = hold_work(data, dir.server_code.migration_step_limit, planned.hold(), id, pool, opened.store.clone());
    let database = opened.database.clone();
    let result = off_the_workers(move || database.operation(work, next, || {}));
    if let Err(error) = off_the_workers(|| opened.stop()) {
        tracing::error!(operation = %id, error = %error, "the database of the operation did not stop");
    }
    off_the_workers(|| end_of_hold(data, id, result))
}

/// The end state and the error JSON of the hold of an operation with no server (`run_direct` and a start), from the
/// result of `Database::operation`. It blocks (a read of the record after a writer error).
pub(crate) fn end_of_hold(data: &Path, id: &str, result: Result<(), ferrobase_data::OperationError>) -> (OpState, Option<Value>) {
    match result {
        Ok(()) => {
            step_line(id, "migrate", "ok");
            (OpState::Done, None)
        }
        Err(ferrobase_data::OperationError::Work(text)) => {
            step_line(id, "migrate", "failed");
            let error = serde_json::from_str(&text).unwrap_or_else(|_| step_error("operation_failed", "migrate", &text));
            (OpState::Failed, Some(error))
        }
        Err(ferrobase_data::OperationError::Writer(error)) => {
            // The commit stands when the transaction wrote its last step (ruling 28).
            let committed = record_conn(data)
                .ok()
                .and_then(|conn| ferrobase_data::package_ops::op_on(&conn, id).ok().flatten())
                .is_some_and(|row| row.step.as_deref() == Some("committed"));
            step_line(id, "migrate", "failed");
            let state = if committed { OpState::DoneWithErrors } else { OpState::Failed };
            (state, Some(step_error("writer", "migrate", &error.to_string())))
        }
    }
}

/// The work of the hold (ruling 17): on the writer thread, in the system scope, with the `_on` forms only (ruling 35).
/// The backup set (ruling 15), then the migration transaction with the checks of step 1 again, the uninstall clean-up, the
/// record writes, the shape check (ruling 34) and the step `committed` as its last statement (ruling 28). An `Err` is the
/// JSON text of `{code, step, message}`, after the transaction rolled back.
pub(crate) fn hold_work(
    data: &Path,
    limit: std::time::Duration,
    hold: HoldPlan,
    id: &str,
    pool: Arc<ferrobase_js::Pool>,
    store: Arc<dyn ferrobase_data::files::BlobStore>,
) -> impl FnOnce(&mut rusqlite::Connection) -> Result<(), String> + Send + 'static {
    let id = id.to_string();
    let root = data.join("backups").join("pre-migration");
    let HoldPlan {
        rows: expected_rows,
        ledger,
        downs,
        uninstall,
        removals,
        ups,
        schema,
        private_tables,
        record_rows: new_rows,
        backup,
        loss_downs,
        lock,
    } = hold;
    let source = FilesBlobSource::of_store(store, tokio::runtime::Handle::current());
    #[cfg(feature = "test-support")]
    let gate = data.join(TEST_GATE);
    move |conn: &mut rusqlite::Connection| -> Result<(), String> {
        let fail = |code: &str, step: &str, message: String| step_error(code, step, &message).to_string();
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::HoldGate) {
            hold_gate(&gate).map_err(|error| fail("test_gate", "backup", error.to_string()))?;
        }
        // The data-loss check of step 1 again, with the counts of the hold: a client can write rows between the plan and
        // the hold (I2 of the final review). A refusal comes before the backup and before the first write.
        let lost = lost_rows(conn, &ledger, &loss_downs).map_err(|refused| fail(&refused.code, "migrate", refused.message))?;
        if !lost.is_empty() {
            return Err(fail(
                "data_loss_needs_permission",
                "migrate",
                format!(
                    "rows were written after the plan, and the downs now lose the data of {}; nothing was changed. Give --allow-data-loss to accept it",
                    lost.join(", ")
                ),
            ));
        }
        let now = now_ms();
        op_set_on(conn, &id, OpState::Running, "backup").map_err(|error| fail(error.code(), "backup", error.to_string()))?;
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::Backup) {
            return Err(fail("backup_failed", "backup", "the backup failed (test fault)".to_string()));
        }
        if backup {
            let set = backup_set(conn, &root, &removals, &source, now)
                .map_err(|cause| fail("backup_failed", "backup", format!("the backup set failed; no migration ran ({cause})")))?;
            op_backup_on(conn, &id, &set).map_err(|error| fail(error.code(), "backup", error.to_string()))?;
            step_line(&id, "backup", "ok");
        } else {
            // No change of the set and no migration: the transaction writes only the rows of `_packages`.
            step_line(&id, "backup", "skipped");
        }
        op_set_on(conn, &id, OpState::Running, "migrate").map_err(|error| fail(error.code(), "migrate", error.to_string()))?;

        let work = OperationWork { downs, uninstall, ups: &ups, expected: ledger };
        let mut before = |conn: &rusqlite::Connection| -> Result<(), String> {
            // Check-then-act: the rows of `_packages` are the rows of the plan, or the plan is void.
            let now_rows: Vec<(String, String, String)> = ferrobase_data::packages::rows_on(conn)
                .map_err(|error| format!("storage: {error}"))?
                .into_iter()
                .map(|row| (row.name, row.version, row.origin))
                .collect();
            if now_rows != expected_rows {
                return Err("plan_stale: the installed packages changed since the plan was made".to_string());
            }
            if let Some((expected, _)) = &lock {
                let now_lock = lock_rows_on(conn).map_err(|error| format!("storage: {error}"))?;
                if now_lock != *expected {
                    return Err("plan_stale: the lockfile changed since the plan was made".to_string());
                }
            }
            for (package, collections, file_fields) in &removals {
                ferrobase_data::uninstall::uninstall_on(conn, package, collections, file_fields, now)
                    .map_err(|error| format!("{}: {error}", error.code()))?;
            }
            Ok(())
        };
        let mut after = |conn: &rusqlite::Connection| -> Result<(), String> {
            ferrobase_data::packages::record_on(conn, &new_rows, now).map_err(|error| format!("storage: {error}"))?;
            if let Some((_, written)) = &lock {
                replace_lock_on(conn, written).map_err(|error| format!("storage: {error}"))?;
            }
            ferrobase_migrate::check_shape(conn, &schema, ferrobase_auth::schema::PRIVATE_OBJECTS, &private_tables)
                .map_err(|error| format!("shape_mismatch: {error}"))?;
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::Migrate) {
                return Err("operation_fault: the migration failed before its commit (test fault)".to_string());
            }
            #[cfg(feature = "test-support")]
            if fault::is(OpFault::KillInHold) {
                fault::abort_now("inside the migration transaction, after its statements");
            }
            // The last statement before the commit (ruling 28).
            op_set_on(conn, &id, OpState::Running, "committed").map_err(|error| format!("{}: {error}", error.code()))
        };
        let mut steps = PoolDataSteps { pool, limit };
        let core = crate::core_package::migrations();
        ferrobase_migrate::run_operation(conn, &work, &mut steps, &core, &mut before, &mut after).map(drop).map_err(|error| {
            let (code, message) = run_error_parts(&error);
            fail(&code, "migrate", message)
        })?;
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::KillAfterCommit) {
            fault::abort_now("after the commit, before the end of the row");
        }
        Ok(())
    }
}

/// A plain connection for the record writes outside the hold: the process holds the lock of the data directory, so no
/// other writer runs.
pub(crate) fn record_conn(data: &Path) -> anyhow::Result<rusqlite::Connection> {
    let file = data.join("db").join("data.sqlite");
    ferrobase_data::connection::open(&file).with_context(|| format!("cannot open {}", file.display()))
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// Ends each `planned` or `running` row of `_package_ops` with the rule of ruling 28 (`committed` → `done_with_errors`,
/// else `interrupted`) and removes the build directory of each. The caller holds the exclusive lock of the data directory,
/// which `serve` holds too, so such a row belongs to a process that died. A database with no such row is not opened for
/// writing. Before the marks, the module tree, the store and the links are made the tree of the lock again
/// ([`tree_of_the_lock`]): a process that died after its build left the entries of its new set; a trim that fails leaves
/// the rows unmarked, so the next start tries again. True when it made the tree (there was a row to mark).
pub(crate) fn mark_crashed(data: &Path, app_dir: &Path) -> anyhow::Result<bool> {
    if !super::record::has_active_op(data)? {
        return Ok(false);
    }
    tree_of_the_lock(data, app_dir)?;
    let conn = record_conn(data)?;
    let ids =
        ferrobase_data::package_ops::interrupt_ops_on(&conn, now_ms()).map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
    for id in ids {
        tracing::warn!(operation = %id, "operation_interrupted: a package operation of a process that ended was marked");
        // The id comes from the table: only a ULID names a directory, and only a real directory (not a link) is removed.
        let build = data.join("packages").join("ops").join(&id);
        if ferrobase_data::is_ulid(&id) && std::fs::symlink_metadata(&build).is_ok_and(|meta| meta.is_dir()) {
            std::fs::remove_dir_all(&build).with_context(|| format!("cannot remove {}", build.display()))?;
        }
    }
    Ok(true)
}

/// Makes the module tree and the links of the lock rows that the database holds, and deletes each store entry, module entry
/// and link that no row names (`trim_npm`), before a command with no server loads the app or plans: a process that died, or
/// a trim that did not end, can leave a tree that is not the tree of the lock, and code would load from it. A data directory
/// with no npm package and no store or module tree is not touched. The caller holds the lock of the data directory. Blocks.
///
/// # Errors
/// `package_store_missing` (with the hint `ferrobase package fetch`) when a store entry that a lock row needs is gone; each
/// other failure (the database cannot be read, a write fails, `npm_case_conflict`, ...) with its own text.
pub(crate) fn tree_of_the_lock(data: &Path, app_dir: &Path) -> anyhow::Result<()> {
    let packages = data.join("packages");
    let has_tree = ["store", "modules", "sources"].iter().any(|name| std::fs::symlink_metadata(packages.join(name)).is_ok());
    if !has_tree {
        return Ok(());
    }
    tracing::info!(event = "npm_tree_of_the_lock", "npm_tree_of_the_lock: the module tree is made from the lock before the load");
    npm::trim_npm(data, app_dir).map_err(|error| match error.downcast_ref::<ModulesError>() {
        Some(ModulesError::StoreMissing(name, version)) => anyhow::anyhow!(
            "package_store_missing: {name}@{version} is in the lockfile and not in the store, so the module tree of the lock cannot be made and nothing was changed; run `ferrobase package fetch` (or start `serve`), which fetches it again"
        ),
        _ => error,
    })
}

/// The trim at the end of an operation with no server that goes on after its plan (ruling 17 of plan 4g): its drop trims,
/// also when a step panics, before the lock of the data directory goes (the lock is declared first, so it drops last).
struct RunTrim<'a> {
    app_dir: &'a Path,
    data: &'a Path,
    /// True when the operation has npm work.
    armed: bool,
}

impl Drop for RunTrim<'_> {
    fn drop(&mut self) {
        if self.armed {
            trim_after(self.app_dir, self.data);
        }
    }
}

/// Steps 1 to 6 on a data directory that this process holds (no server; ruling 25). A refusal of the plan is an
/// [`OpRefused`] in the error, with nothing written; an operation that started ends with its row (`done`, `failed` or
/// `done_with_errors`).
///
/// # Errors
/// The [`OpRefused`] of a plan; a data directory that cannot be locked or read; a record that cannot be written.
pub async fn run_direct(app_dir: &Path, data: &Path, request: OpRequest) -> anyhow::Result<OpOutcome> {
    // Held to the end: no server and no other command runs on the directory while the operation runs.
    let lock = off_the_workers(|| {
        crate::check_data_dir(data, false)?;
        crate::lock_data_dir(data)
    })?;
    // The plan runs on the tree of the lock: the marks make it when there is a row to mark; else (and for a dry run, which
    // marks nothing) it is made here. One trim either way.
    // A failure whose text leads with its code (`package_store_missing`, `npm_case_conflict`, ...) is a refusal with that
    // code: nothing of the operation was written. Another failure (an I/O error) stays as it is.
    let refused = |error: anyhow::Error| {
        let text = format!("{error:#}");
        let refusal = OpRefused::of_text(&text, "");
        if refusal.code.is_empty() { error } else { anyhow::Error::from(refusal) }
    };
    let repaired = !request.dry_run && off_the_workers(|| mark_crashed(data, app_dir)).map_err(refused)?;
    if !repaired {
        off_the_workers(|| tree_of_the_lock(data, app_dir)).map_err(refused)?;
    }
    let mut dir = off_the_workers(|| dir_settings(app_dir, data))?;
    let rust = rust_packages()?;
    let planned = match plan_step(app_dir, data, &request, &mut dir, rust, MemoryCheck::InPlan).await {
        Ok(planned) => planned,
        Err(refused) => {
            tracing::error!(code = %refused.code, "operation_refused: {refused}");
            return Err(refused.into());
        }
    };
    // With no server the operation does not know which platforms a later `serve` serves (ruling 19 of plan 4e).
    super::live::native_check_skipped("no server runs");
    if request.dry_run {
        return Ok(OpOutcome { operation: None, plan: planned.plan, state: OpState::Planned.as_str().to_string(), error: None });
    }
    // From here each end of the operation trims, a panic of a step too (`plan_step` trimmed after a refusal and a dry run).
    let trim = RunTrim { app_dir, data, armed: planned.npm_source.is_some() };

    // Step 2: the record.
    let id = new_op_id(now_ms());
    let begun = off_the_workers(|| -> anyhow::Result<()> {
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::Begin) {
            anyhow::bail!("storage: the record of the operation cannot be written (test fault)");
        }
        let conn = record_conn(data)?;
        op_begin_on(&conn, &id, request.kind.as_str(), &planned.plan, &request.actor.text(), now_ms())
            .map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
        step_line(&id, "plan", "ok");
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::Stale) {
            // Another writer between step 1 and the hold: a ledger row that the plan did not read.
            conn.execute(
                "INSERT INTO _migrations (package, name, checksum, applied_at, down, down_step, data_step) VALUES ('stale', '0001_stale.sql', 'stale', 0, NULL, NULL, 0)",
                [],
            )?;
        }
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::StalePackages) {
            // Another writer between step 1 and the hold: a `_packages` row of another version than the plan read.
            conn.execute("UPDATE _packages SET version = '0.0.1' WHERE name = 'demo'", [])?;
        }
        Ok(())
    });
    // The plan already put the manifests of the new packages in the store: a record that fails must not leave them (the
    // drop of `trim` removes them).
    begun?;
    let ops_dir = data.join("packages").join("ops").join(&id);
    let ended = run_started(data, &dir, &planned, &id, &ops_dir).await;
    let (state, error) = ended;
    let end_written = off_the_workers(|| -> anyhow::Result<()> {
        // The build output of the operation goes with its end.
        if let Err(error) = std::fs::remove_dir_all(&ops_dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(operation = %id, error = %error, "the build directory of the operation was not removed");
        }
        let conn = record_conn(data)?;
        #[cfg(feature = "test-support")]
        if fault::is(OpFault::End) {
            anyhow::bail!("storage: the end of the operation cannot be written (test fault)");
        }
        op_end_on(&conn, &id, state, error.as_ref(), now_ms()).map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))
    });
    // After the build output is gone: the trim makes the tree of the lock rows that the database holds now, so that a failed
    // operation leaves the last good state, and deletes what no row names (ruling 17 of plan 4g). It runs also when the end
    // cannot be written.
    drop(trim);
    end_written?;
    if let Some(error) = &error {
        tracing::error!(operation = %id, code = %error["code"].as_str().unwrap_or_default(), "operation_failed");
    }
    drop(lock);
    Ok(OpOutcome { operation: Some(id), plan: planned.plan, state: state.as_str().to_string(), error })
}

#[cfg(test)]
mod tests {
    use ferrobase_packages::npm::{Integrity, Store, UnpackLimits, fake::tgz};
    use futures_util::FutureExt as _;

    use super::*;

    /// A data directory with a database, and one store entry that no lock row names.
    fn data_with_a_fetched_entry() -> (tempfile::TempDir, PathBuf, PathBuf, Store, Integrity) {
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
        (dir, data, app, store, integrity)
    }

    /// A plan whose future is dropped while it waits (a cancelled request task) trims what it fetched (final pass of Task
    /// 14). The future has the shape of `plan_step`: the guard is made before the first await.
    #[test]
    fn a_dropped_plan_trims_what_it_fetched() {
        let (_dir, data, app, store, integrity) = data_with_a_fetched_entry();
        let waits = |with_npm: bool, goes_on: bool| {
            let (data, app) = (data.clone(), app.clone());
            async move {
                let mut trim = PlanTrim { app_dir: &app, data: &data, with_npm: false, goes_on: false };
                trim.with_npm = with_npm;
                trim.goes_on = goes_on;
                std::future::pending::<()>().await;
            }
        };
        // The twins first: no npm work, and a plan that goes on (the run trims at its end), keep the entry.
        assert!(waits(false, false).now_or_never().is_none());
        assert!(store.contains(&integrity), "a plan with no npm work does not trim");
        assert!(waits(true, true).now_or_never().is_none());
        assert!(store.contains(&integrity), "a plan that goes on is trimmed by the run, not by the guard");

        assert!(waits(true, false).now_or_never().is_none());
        assert!(!store.contains(&integrity), "the dropped plan trims the entry that no lock row names");
    }

    /// A guard that a task holds when its runtime shuts down (the drop of the runtime drops the task) trims, with no panic
    /// and no wait on the runtime: on a multi-thread runtime and on a current-thread one.
    #[test]
    fn a_guard_dropped_while_the_runtime_shuts_down_trims() {
        for multi in [true, false] {
            let (_dir, data, app, store, integrity) = data_with_a_fetched_entry();
            let runtime = if multi {
                tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
            } else {
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
            };
            let (held, holding) = tokio::sync::oneshot::channel();
            ferrobase_log::spawn_on(runtime.handle(), async move {
                let _trim = PlanTrim { app_dir: &app, data: &data, with_npm: true, goes_on: false };
                let _ = held.send(());
                std::future::pending::<()>().await;
            });
            runtime.block_on(holding).unwrap();
            assert!(store.contains(&integrity), "multi {multi}: the guard is held");
            drop(runtime);
            assert!(!store.contains(&integrity), "multi {multi}: the guard trimmed as the runtime shut down");
        }
    }

    /// `plan_step` itself: its future is dropped while the registry holds the first request of the plan (the packument of
    /// the asked package), and the drop trims the store entry that no lock row names. So the guard exists before the plan's
    /// first await on the registry.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plan_step_trims_when_its_future_is_dropped_at_the_first_request() {
        let (_dir, data, app, store, integrity) = data_with_a_fetched_entry();
        ferrobase_data::connection::open(data.join("db/data.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE _packages (name TEXT PRIMARY KEY NOT NULL, kind TEXT NOT NULL, origin TEXT NOT NULL, version TEXT NOT NULL, source TEXT NOT NULL, manifest TEXT NOT NULL, schema TEXT, grants TEXT NOT NULL, installed_at INTEGER NOT NULL, updated_at INTEGER NOT NULL) STRICT",
            )
            .unwrap();
        let registry = ferrobase_packages::npm::fake::FakeRegistry::start(Vec::new()).await;
        let gate = registry.hold("/@acme%2fcrm");
        let flags = vec![("packages.npmRegistry".to_string(), registry.url()), ("fetch.allowCidr".to_string(), "127.0.0.0/8".to_string())];
        let mut dir = dir_settings_with(&app, &data, flags).unwrap();
        let request = OpRequest {
            kind: OpKind::Install,
            specs: vec![Spec::parse(OpKind::Install, "@acme/crm@^1").unwrap()],
            dry_run: false,
            allow_data_loss: false,
            files_gone: false,
            skip_memory_check: false,
            keep_prebuilt_native: false,
            new_store_binary: false,
            grants: Vec::new(),
            grant_all: false,
            actor: super::super::request::Actor::Cli,
        };
        let mut plan = Box::pin(plan_step(&app, &data, &request, &mut dir, RustPackages::default(), MemoryCheck::InPlan));
        tokio::select! {
            ended = &mut plan => panic!("the plan ended while the registry held its request: {:?}", ended.err()),
            () = gate.reached() => {}
        }
        assert!(store.contains(&integrity), "the plan trims nothing while it waits");
        drop(plan);
        assert!(!store.contains(&integrity), "the dropped plan trims the entry that no lock row names");
        drop(gate);
    }

    /// The down of a column drop as `migrate generate` writes it (the fixture `extra-1.1.0`, 0002).
    const GENERATED: &str = "-- This step loses the data of: extra_items.pinned\n\
CREATE TABLE \"_new_extra_items\" (\"id\" TEXT PRIMARY KEY NOT NULL, \"title\" TEXT NOT NULL) STRICT;\n\
INSERT INTO \"_new_extra_items\" (\"id\", \"title\")\nSELECT \"id\", \"title\" FROM \"extra_items\";\n\
DROP TABLE \"extra_items\";\n\
ALTER TABLE \"_new_extra_items\" RENAME TO \"extra_items\";\n\
CREATE INDEX \"ix_extra_items:_seq\" ON \"extra_items\" (\"_seq\");\n";

    fn losses(section: &str) -> Vec<(String, Option<String>)> {
        counted_losses(section).unwrap().into_iter().map(|loss| (loss.table, loss.column)).collect()
    }

    #[test]
    fn the_generated_rebuild_loses_only_the_column() {
        assert_eq!(losses(GENERATED), [("extra_items".to_string(), Some("pinned".to_string()))]);
    }

    #[test]
    fn a_hand_written_drop_and_create_loses_the_table() {
        let section = "-- This step loses the data of: extra_items.pinned\nDROP TABLE \"extra_items\";\n\
CREATE TABLE \"_new_extra_items\" (\"id\" TEXT PRIMARY KEY NOT NULL) STRICT;\n\
ALTER TABLE \"_new_extra_items\" RENAME TO \"extra_items\";\n";
        assert!(losses(section).contains(&("extra_items".to_string(), None)), "{:?}", losses(section));
    }

    #[test]
    fn a_comment_with_the_rename_text_is_no_rebuild() {
        let section = "-- ALTER TABLE \"_new_extra_items\" RENAME TO \"extra_items\"\nDROP TABLE \"extra_items\";\n";
        assert_eq!(losses(section), [("extra_items".to_string(), None)]);
    }

    #[test]
    fn a_downgrade_of_a_package_that_the_new_set_lacks_is_refused() {
        let refused = older_migrations(&[], "extra").map(drop).map_err(|refusal| refusal.code);
        assert_eq!(refused, Err("plan_internal_error".to_string()));
    }
}
