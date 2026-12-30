//! `ferrobase seed` (plan 4d, Task 9; rulings 17, 19, 29, 42, 47, 48, 49).
//!
//! The command tries the control socket of the data directory first, as `ferrobase backup now` does: a server that holds the
//! directory gets the op `seed.run` and the command prints its answer. With no server the command holds the lock of the
//! directory itself:
//!
//! - No database: a fresh run in `<data>/seed-run/` with the key source and the files, mail and push settings of the
//!   directory, then, under the lock, the moves `secret.key`, `files/`, and `db/` last. A failure removes the scratch
//!   directory and leaves the directory with no database. A `secret.key` or a `files/` with no `db/` is what a cut move left:
//!   they are removed first.
//! - A database: the checks of the dev mark and of the migrations on a read-only connection, before any open, so that a
//!   refusal changes no byte; then the start of `serve` (with no listener, no control socket and no scheduler), an in-place
//!   run, and a stop in order.
use std::{
    os::unix::fs::DirBuilderExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail};
use ferrobase_auth::control::{self, Reach};
use ferrobase_config::{Layers, Registry};
use ferrobase_js::seed::SeedEnv;
use ferrobase_migrate::PackageMigrations;
use serde_json::{Value, json};

use crate::{
    AuthStart, ServerCodeFlags, Settings,
    app::App,
    backend::{self, BackendInputs, STOP_LIMIT, Stop},
    file_settings::FileSettings,
    mail_settings::MailSettings,
    migrate::Outcome,
    push_settings::PushSettings,
    seed_run::{FreshRun, RunKind, SeedLimit, SeedReport, SeedRun, auth_inputs_of, off_the_workers, run_seeds},
    seed_settings::{seed_env_of, seed_limit_of, seed_start_of, seed_utc_offset_of},
    serve_settings,
};

/// The environment of a seed that no flag and no setting names (ruling 13).
const DEFAULT_ENV: &str = "dev";

/// The arguments of `ferrobase seed`.
pub struct SeedArgs {
    /// The data directory.
    pub data: PathBuf,
    /// The app directory.
    pub app: PathBuf,
    /// `--env`; else the setting `seed.env`, else `dev`.
    pub env: Option<String>,
    /// `--production-seed`: seed a database that no development run marked.
    pub production_seed: bool,
    /// `--json`: the report as one JSON document.
    pub json: bool,
    /// `--seed-limit-ms`; else the setting `seed.limitMs`, else 600,000 ms. (`Option`: with a default here, the flag would
    /// win over the setting.)
    pub limit: Option<Duration>,
    /// `--test-held-limits` (feature `test-support`): the pool and the writer of the run get one frozen timer, as for
    /// `serve --test-held-limits`, so that no limit of a hook or a call comes by real time.
    #[cfg(feature = "test-support")]
    pub held_limits: bool,
}

/// The environment, the call limit, the first time of the seed clock and the offset of the seed's local midnight of one
/// run (rulings 13, 18, 46).
pub(crate) struct Plan {
    pub env: SeedEnv,
    pub limit: Duration,
    pub start_ms: i64,
    pub utc_offset_minutes: i16,
}

/// The plan of a run from the flags and the settings of `layers`.
///
/// # Errors
///
/// `seed_env_name`, `invalid_config`: a name, a clock, an offset or a limit that the settings refuse.
pub(crate) fn plan_of(layers: &Layers, registry: &Registry, env: Option<&str>, limit_ms: Option<u64>) -> anyhow::Result<Plan> {
    let env = seed_env_of(env, layers, registry, DEFAULT_ENV)?;
    let limit = seed_limit_of(limit_ms, layers, registry)?;
    // A clock that cannot be read is an error: a seed clock that starts at the epoch would put the dates of the rows in 1970.
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).context("the system clock is before 1970")?;
    let now = i64::try_from(since.as_millis()).context("the system clock is too far in the future")?;
    let start_ms = seed_start_of(layers, registry)?.start_ms(now);
    let utc_offset_minutes = seed_utc_offset_of(layers, registry)?;
    Ok(Plan { env, limit, start_ms, utc_offset_minutes })
}

/// `ferrobase seed` (rulings 17, 19, 29).
///
/// # Errors
///
/// `production_seed_needed`, `seed_env_name`, `seed_running`, `seed_migrations_pending`, `seed_reload_pending`, and the errors
/// of the seed run (`seed_failed` and the others of `run_seeds`).
pub async fn run(args: SeedArgs) -> anyhow::Result<Outcome> {
    let json = args.json;
    let report = match control::reach(&args.data) {
        Ok(Reach::Socket(stream)) => through_server(stream, &args).await?,
        Ok(Reach::Direct(plain)) => {
            // The lock of every other command (it also refuses a cut restore). The plain lock goes first: a second lock of the
            // same file from this process would not be granted.
            drop(plain);
            let lock = crate::lock_data_dir(&args.data)?;
            let done = direct(&args).await;
            // The lock goes last: the moves and the stop of the backend end before it.
            drop(lock);
            serde_json::to_value(done?).context("the report does not serialize")?
        }
        Ok(Reach::Unreachable { cause }) => {
            let cause = cause.map_or_default(|text| format!(": {text}"));
            bail!("server_unreachable: a server holds the data directory and its control socket does not answer{cause}")
        }
        Err(error) => bail!("{}: {}", error.code, error.message),
    };
    let stdout = if json { format!("{report}\n") } else { text_of(&report) };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// `seeded <n> packages for the environment <env> (run <r>): <names>; deleted <d> rows`.
fn text_of(report: &Value) -> String {
    let names: Vec<&str> = report["seeded"].as_array().map_or_default(|names| names.iter().filter_map(Value::as_str).collect());
    format!(
        "seeded {} packages for the environment {} (run {}): {}; deleted {} rows\n",
        names.len(),
        report["env"].as_str().unwrap_or(""),
        report["run"].as_i64().unwrap_or(0),
        names.join(", "),
        report["deleted"].as_u64().unwrap_or(0)
    )
}

/// The op `seed.run` of the server that holds the directory. The answer comes when the run ends (ruling 49).
async fn through_server(stream: std::os::unix::net::UnixStream, args: &SeedArgs) -> anyhow::Result<Value> {
    let limit_ms = args.limit.map(|limit| u64::try_from(limit.as_millis()).unwrap_or(u64::MAX));
    // The server seeds with the app of its start: the op compares this path with its own, so that `--app` is not ignored.
    let app = std::fs::canonicalize(&args.app).with_context(|| format!("cannot read {}", args.app.display()))?;
    let request = json!({
        "v": control::VERSION,
        "op": "seed.run",
        "args": { "app": app, "env": args.env, "productionSeed": args.production_seed, "limitMs": limit_ms },
    });
    let answer = control::call(stream, &request).await.map_err(|error| anyhow!("{}: {}", error.code, error.message))?;
    if answer["ok"] == true {
        return Ok(answer["result"].clone());
    }
    let code = answer["error"]["code"].as_str().unwrap_or("seed_failed");
    let message = answer["error"]["message"].as_str().unwrap_or("");
    bail!("{code}: {message}")
}

/// Everything of the app and the directory that a run needs, resolved as `serve` resolves it.
struct Prepared {
    inputs: BackendInputs,
    auth: ferrobase_auth::settings::AuthSettings,
    env_values: ferrobase_auth::secrets::EnvValues,
    secret_keys: Vec<String>,
    restart_keys: std::collections::BTreeSet<String>,
    settings: Settings,
    plan: Plan,
}

/// The settings of the directory (its `ferrobase.toml`, its `.env`, the environment) and the app, with no database open.
async fn prepare(args: &SeedArgs) -> anyhow::Result<Prepared> {
    let mut registry = serve_settings::registry()?;
    let mut layers = serve_settings::layers(&args.data, Some(&args.app), None, &AuthStart::default())?;
    serve_settings::check(&layers, &registry)?;
    crate::stored_settings::fall_back_core(&mut layers, &registry, &args.data, None);
    let limit_ms = args.limit.map(|limit| u64::try_from(limit.as_millis()).unwrap_or(u64::MAX));
    let plan = plan_of(&layers, &registry, args.env.as_deref(), limit_ms)?;
    let settings = Settings {
        server_code: serve_settings::server_code_of(ServerCodeFlags::default(), &layers, &registry)?,
        files: FileSettings::resolve(&layers, &registry)?,
        mail: MailSettings::resolve(&layers, &registry)?,
        push: PushSettings::resolve(&layers, &registry)?,
        #[cfg(feature = "test-support")]
        test: crate::TestSeams { held_limits: args.held_limits, ..crate::TestSeams::default() },
        ..Settings::default()
    };
    let rust = crate::rust_packages_of(&settings)?;
    let (auth, env_values) = crate::load_auth_settings(layers.clone(), &registry)?;
    // The operator packages of the data directory are in the set (ruling 36 of plan 4c), and the npm ones load from the tree
    // of the lock (the caller holds the lock of the directory).
    crate::seed_run::off_the_workers(|| crate::operation::steps::tree_of_the_lock(&args.data, &args.app))?;
    let operator = crate::operation::record::operator_rows(&args.data)?;
    let roles = crate::core_package::ManagerRoles::of(&auth);
    let loaded = App::load_in(&args.app, &args.data, &roles, rust.clone(), &operator).await?;
    crate::stored_settings::settle_packages(&mut layers, &registry, &args.data, &loaded.packages)?;
    let package_settings = crate::package_settings::resolve_package_settings(&loaded.packages, &layers, &mut registry)?;
    for warning in &package_settings.warnings {
        tracing::warn!(code = warning.code, "{}: {}", warning.code, warning.message);
    }
    let mut secret_keys: Vec<String> = registry.secret_keys().map(String::from).collect();
    secret_keys.extend(package_settings.secret_keys);
    let loaded_memory_max = settings.server_code.pool().runtime.loaded_memory_max_bytes;
    let inputs =
        BackendInputs::load(&args.app, &roles, rust, package_settings.config, &operator, Some(&args.data), loaded_memory_max).await?;
    Ok(Prepared { inputs, auth, env_values, secret_keys, restart_keys: package_settings.restart_keys, settings, plan })
}

/// The run with the lock of the directory held: a fresh run, or an in-place run (ruling 19).
async fn direct(args: &SeedArgs) -> anyhow::Result<SeedReport> {
    crate::check_data_dir(&args.data, false)?;
    match database_file(&args.data)? {
        None => fresh(args).await,
        Some(file) => in_place(args, &file).await,
    }
}

/// The database file of `data`, or `None` when the directory has none. The directory is resolved one time, so that the
/// read-only open can refuse a link in the rest of the path.
fn database_file(data: &Path) -> anyhow::Result<Option<PathBuf>> {
    let data = std::fs::canonicalize(data).with_context(|| format!("cannot read {}", data.display()))?;
    let file = data.join("db").join("data.sqlite");
    match std::fs::symlink_metadata(&file) {
        Ok(_) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", file.display())),
    }
}

/// True when the database carries the dev mark (`_meta('dev')`). A read-only connection: no byte changes.
fn has_dev_mark(file: &Path) -> anyhow::Result<bool> {
    let conn = ferrobase_data::connection::open_unchanged(file, true).with_context(|| format!("cannot open {}", file.display()))?;
    let read = || -> rusqlite::Result<bool> {
        let has_meta: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_meta')", [], |row| row.get(0))?;
        if !has_meta {
            return Ok(false);
        }
        conn.query_row("SELECT EXISTS (SELECT 1 FROM _meta WHERE key = 'dev')", [], |row| row.get(0))
    };
    read().with_context(|| format!("cannot read {}", file.display()))
}

/// The migrations of the app that the database has not applied (`package/name`), from a read-only connection.
fn pending_migrations(file: &Path, migrations: &[PackageMigrations]) -> anyhow::Result<Vec<String>> {
    let conn = ferrobase_data::connection::open_unchanged(file, true).with_context(|| format!("cannot open {}", file.display()))?;
    let status = ferrobase_migrate::status(&conn, migrations).context("the migrations of the database cannot be read")?;
    Ok(status.iter().flat_map(|package| package.pending.iter().map(|name| format!("{}/{name}", package.package.as_str()))).collect())
}

/// The command that applies the pending migrations, with the paths of the seed, quoted for the shell. A dev-marked database
/// is migrated by a start of `dev`. Any other database is migrated only by a start of `serve`, which makes the
/// pre-migration backup.
fn migrating_command(marked: bool, app: &Path, data: &Path) -> String {
    let command = if marked { "dev" } else { "serve" };
    let (app, data) = (ferrobase_build::shell_word(&app.to_string_lossy()), ferrobase_build::shell_word(&data.to_string_lossy()));
    format!("ferrobase {command} --app {app} --data {data}")
}

/// An in-place run on the database `file` (ruling 42): the checks first, with no open, then the start of `serve` with the
/// settings of the directory.
async fn in_place(args: &SeedArgs, file: &Path) -> anyhow::Result<SeedReport> {
    let owned = file.to_path_buf();
    let marked = ferrobase_log::spawn_blocking(move || has_dev_mark(&owned)).await.context("the check of the dev mark did not end")??;
    if !marked && !args.production_seed {
        bail!("production_seed_needed: this database was not made by `ferrobase dev` or a seed run: give --production-seed to seed it");
    }
    let Prepared { inputs, auth, env_values, secret_keys, restart_keys, mut settings, plan } = prepare(args).await?;
    settings.server_code.public_url = Some(auth.public_url.clone());
    let (owned, migrations) = (file.to_path_buf(), inputs.migrations.clone());
    let pending = ferrobase_log::spawn_blocking(move || pending_migrations(&owned, &migrations))
        .await
        .context("the check of the migrations did not end")??;
    if !pending.is_empty() {
        bail!(
            "seed_migrations_pending: the database has migrations that are not applied ({}): start `{}` once, stop it, then run the seed again",
            pending.join(", "),
            migrating_command(marked, &args.app, &args.data)
        );
    }
    if !marked {
        tracing::warn!(event = "production_seed", env = %plan.env.as_str(), "production_seed: seeding a database that no development run marked");
    }
    let mut auth_inputs = auth_inputs_of(&args.data, auth, env_values, secret_keys)?;
    auth_inputs.add_package_keys(Vec::new(), restart_keys);
    let timer = crate::hook_timer(&settings);
    // The command is one start with no server: its backend pool and its seed pool share one value.
    let counts = ferrobase_js::EngineCounts::new();
    let pool_settings = inputs.app.pool_settings(settings.server_code.pool(), inputs.package_config.clone(), &counts)?;
    let pool = backend::start_pool(inputs.bundle.clone(), inputs.app.schema.clone(), pool_settings, timer.clone())
        .await
        .with_context(|| format!("the server code of {} failed to load", inputs.app.dir.display()))?;
    let convert = std::sync::Arc::new(crate::convert_settings::service_of(settings.convert)?);
    let started = off_the_workers(|| {
        let mut opened = backend::open_backend(&inputs, &args.data, &settings, pool, timer)?;
        // The run is one task of an operator: the schedules of the cron wait for the next `serve`.
        opened.seeded = true;
        let with = backend::ServiceSettings {
            files: &settings.files,
            mail: &settings.mail,
            push: &settings.push,
            convert: &convert,
            thumbs: &std::sync::Arc::new(crate::thumbs_http::ThumbWork::new()),
            keep_mail: None,
        };
        backend::finish_backend(opened, &inputs, &auth_inputs, &with, None)
    })
    .map_err(backend::StartFailure::into_error)?;
    let run = SeedRun {
        inputs: &inputs,
        kind: RunKind::InPlace(started.live_handles()),
        env: plan.env,
        start_ms: plan.start_ms,
        utc_offset_minutes: plan.utc_offset_minutes,
        limit: SeedLimit::timer(plan.limit),
        server_code: settings.server_code.clone(),
        counts,
    };
    let report = run_seeds(run).await;
    let stopped = started.stop_until(Stop::Final, tokio::time::sleep(STOP_LIMIT)).await;
    let report = report?;
    stopped.map_err(|error| anyhow!("the backend did not stop: {error:?}"))?;
    Ok(report)
}

/// A fresh run for a directory with no database (rulings 19, 47).
async fn fresh(args: &SeedArgs) -> anyhow::Result<SeedReport> {
    let data = &args.data;
    // The settings and the app first: a refusal of them removes nothing.
    let Prepared { inputs, auth, env_values, secret_keys, settings, plan, .. } = prepare(args).await?;
    let db = data.join("db");
    // `db/` with no database in it: an empty directory is replaced by the move; anything else is not ours to remove.
    if std::fs::symlink_metadata(&db).is_ok() {
        std::fs::remove_dir(&db)
            .with_context(|| format!("seed_dir_not_empty: {} holds files but no database; remove them first", db.display()))?;
    }
    // What a cut move left: a new run puts its own (ruling 47).
    remove_path(&data.join("secret.key"))?;
    remove_path(&data.join("files"))?;
    let scratch = data.join("seed-run");
    remove_path(&scratch)?;
    std::fs::DirBuilder::new().mode(0o700).create(&scratch).with_context(|| format!("cannot make {}", scratch.display()))?;
    let kind = RunKind::Fresh(Box::new(FreshRun {
        dir: &scratch,
        auth,
        env_values,
        secret_keys,
        files: settings.files.clone(),
        mail: settings.mail.clone(),
        push: settings.push.clone(),
        timer: crate::hook_timer(&settings),
    }));
    let run = SeedRun {
        inputs: &inputs,
        kind,
        env: plan.env,
        start_ms: plan.start_ms,
        utc_offset_minutes: plan.utc_offset_minutes,
        limit: SeedLimit::timer(plan.limit),
        server_code: settings.server_code.clone(),
        // A fresh run with no server: its seed pool has counts of its own.
        counts: ferrobase_js::EngineCounts::new(),
    };
    let moved = match run_seeds(run).await {
        Ok(report) => move_in(&scratch, data).map(|()| report),
        Err(error) => Err(error),
    };
    // A failed run leaves the directory with no database; a finished one has moved everything that it keeps.
    if let Err(error) = remove_path(&scratch) {
        tracing::warn!(error = %format!("{error:#}"), "the scratch directory of the seed run was not removed");
    }
    moved
}

/// Moves the result of a fresh run into `data`: `secret.key` (when the run made one), then `files/`, then `db/` last: a
/// directory that has `db/` has all of it (ruling 47).
fn move_in(scratch: &Path, data: &Path) -> anyhow::Result<()> {
    for name in ["secret.key", "files", "db"] {
        let from = scratch.join(name);
        if std::fs::symlink_metadata(&from).is_err() {
            continue;
        }
        std::fs::rename(&from, data.join(name)).with_context(|| format!("cannot move {} into {}", from.display(), data.display()))?;
    }
    Ok(())
}

/// Removes a file, a link or a directory tree; a path that is not there is done.
fn remove_path(path: &Path) -> anyhow::Result<()> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => Err(error),
    };
    removed.with_context(|| format!("cannot remove {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migrating_command_quotes_a_path_for_the_shell() {
        let (app, data) = (Path::new("/work/my app"), Path::new("/srv/data$1"));
        assert_eq!(migrating_command(true, app, data), "ferrobase dev --app '/work/my app' --data '/srv/data$1'");
        assert_eq!(
            migrating_command(false, Path::new("/work/app"), Path::new("/srv/it's")),
            r"ferrobase serve --app /work/app --data '/srv/it'\''s'"
        );
    }
}
