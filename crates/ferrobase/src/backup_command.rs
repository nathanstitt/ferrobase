//! `ferrobase backup now|list|restore|new-key` (plan 1e-6, rulings 17, 18, 19 and 22).
//!
//! - `now` goes through the control socket when a server runs on `--data`; else it takes the lock of the data directory
//!   and makes the set itself. The direct path opens the database with the writer path (`open_direct`, the same open as
//!   every auth command), so the WAL and its shared-memory file exist while the copy reads the source. Never both paths.
//! - `list` reads the target itself and changes nothing: it makes no directory, no lock and no owner record (`claim_owner`
//!   is never called). It never asks a server, so it works while a set runs, shows a damaged set, and reads the target of
//!   `--config`.
//! - `restore` runs only with no server. The backup key and the S3 secret come from the env or `.env` only.
//! - `new-key` prints a key once and writes it nowhere.
//!
//! No output holds a backup key (except `new-key`'s stdout), an S3 secret, a URL, a query or the body of an S3 answer: an
//! error is a fixed text (`BackupError`) with at most a set id, a name, a count and a status.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use ferrobase_auth::control::{self, Reach};
use ferrobase_auth::secrets::{KeyFit, key_fits};
use ferrobase_backup::manifest::{Kind, SetId};
use ferrobase_backup::restore::{KEY_LOSS_WARNING, OLD_TARGET_NOTICE};
use ferrobase_backup::target::{LocalTarget, Target, read_owner};
use ferrobase_backup::{BackupError, BackupKey, RestoreArgs, S3Target, read_sealed_manifest, restore};
use ferrobase_config::{EnvValues, Layers, Registry};
use ferrobase_data::files::Files;
use ferrobase_data::{Clock, Database, SystemClock, database_file};
use ferrobase_s3::S3Secret;
use serde_json::{Value, json};

use crate::auth_command::{DirectInputs, failure, open_direct, secure_data, unreachable_answer};
use crate::backup_service::{BackupService, backup_parts};
use crate::backup_settings::{BACKUP_KEY_ENV, BackupSettings, BackupTargetChoice, EnvS3Secret, S3_SECRET_KEY, backup_key, checked_dir};
use crate::file_settings::FileSettings;
use crate::files_http::MasterFileKey;
use crate::migrate::Outcome;
use crate::store_service::open_store;
use crate::{AuthStart, serve_settings};

/// Where a command reads sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SetPlace {
    /// The target of `backup.target`.
    Target,
    /// `<data>/backups/pre-migration`.
    PreMigration,
}

/// The commands of ruling 22.
#[derive(Debug, Clone)]
pub enum BackupCommand {
    /// One set now.
    Now {
        /// `--data`.
        data: PathBuf,
        /// `--config`.
        config: Option<PathBuf>,
        /// `--env-file`.
        env_file: Option<PathBuf>,
        /// `--public-url`.
        public_url: Option<String>,
        /// `--app`.
        app: Option<PathBuf>,
        /// `--json`.
        json: bool,
    },
    /// The sets of a place.
    List {
        /// `--data`.
        data: PathBuf,
        /// `--from`.
        from: SetPlace,
        /// `--config`.
        config: Option<PathBuf>,
        /// `--env-file`.
        env_file: Option<PathBuf>,
        /// `--json`.
        json: bool,
    },
    /// Puts a set in a data directory.
    Restore {
        /// The set id.
        set: String,
        /// `--data`.
        data: PathBuf,
        /// `--from`.
        from: SetPlace,
        /// `--replace`.
        replace: bool,
        /// `--config`.
        config: Option<PathBuf>,
        /// `--env-file`.
        env_file: Option<PathBuf>,
        /// `--json`.
        json: bool,
    },
    /// A new backup key.
    NewKey,
}

/// What a command printed when it worked: the JSON document, the text form, the lines for stderr, and the lines that stdout
/// has in the text form and stderr has with `--json` (stdout is then the one document).
struct Done {
    document: Value,
    text: String,
    notes: String,
    json_notes: String,
}

/// The failure that a command has (the answer of the socket's form).
type Failed = Value;

/// Runs a command.
///
/// # Errors
/// A failure to read the arguments; each other failure is an `Outcome` with exit 1.
pub async fn run(command: BackupCommand) -> anyhow::Result<Outcome> {
    Ok(match command {
        BackupCommand::Now { data, config, env_file, public_url, app, json } => {
            let given = Given { data, config, env_file };
            outcome(json, now(&given, public_url, app).await)
        }
        BackupCommand::List { data, from, config, env_file, json } => outcome(json, list(&Given { data, config, env_file }, from).await),
        BackupCommand::Restore { set, data, from, replace, config, env_file, json } => {
            outcome(json, restore_set(&Given { data, config, env_file }, &set, from, replace).await)
        }
        BackupCommand::NewKey => new_key(),
    })
}

/// The flags that every command with a data directory has.
struct Given {
    data: PathBuf,
    config: Option<PathBuf>,
    env_file: Option<PathBuf>,
}

fn outcome(json: bool, result: Result<Done, Failed>) -> Outcome {
    match result {
        Ok(done) if json => {
            Outcome { code: 0, stdout: format!("{}\n", done.document), stderr: format!("{}{}", done.notes, done.json_notes) }
        }
        Ok(done) => Outcome { code: 0, stdout: done.text, stderr: done.notes },
        Err(answer) if json => Outcome { code: 1, stdout: format!("{answer}\n"), stderr: String::new() },
        Err(answer) => {
            let code = answer["error"]["code"].as_str().unwrap_or("storage");
            let message = answer["error"]["message"].as_str().unwrap_or("");
            Outcome { code: 1, stdout: String::new(), stderr: format!("error: {code}: {message}\n") }
        }
    }
}

/// The fixed text of a backup error with its fixed code.
fn backup_failure(error: &BackupError) -> Failed {
    failure(error.code(), &error.to_string())
}

/// A refusal of the settings or of the arguments. The messages of the settings name a key and a source, never a value.
fn refused(error: &anyhow::Error) -> Failed {
    failure("invalid_request", &format!("{error:#}"))
}

fn storage(error: &anyhow::Error) -> Failed {
    failure("storage", &format!("{error:#}"))
}

/// The failure of `BackupService::open` (a directory that cannot be used, a bucket that refuses the probe): a storage fault,
/// with the code of a backup error when the cause is one.
fn open_failure(error: &anyhow::Error) -> Failed {
    match error.downcast_ref::<BackupError>() {
        Some(cause) => backup_failure(cause),
        None => storage(error),
    }
}

/// `now`: the socket, or the direct path under the lock. The lock goes last.
async fn now(given: &Given, public_url: Option<String>, app: Option<PathBuf>) -> Result<Done, Failed> {
    secure_data(&given.data)?;
    let answer = match control::reach(&given.data) {
        Ok(Reach::Socket(stream)) => {
            let request = json!({"v": control::VERSION, "op": "backup.now", "args": {}});
            match control::call(stream, &request).await {
                Ok(answer) => answer,
                Err(error) => return Err(failure(error.code, &error.message)),
            }
        }
        Ok(Reach::Direct(lock)) => {
            let made = now_direct(given, public_url, app).await;
            drop(lock);
            made?
        }
        Ok(Reach::Unreachable { cause }) => return Err(unreachable_answer(cause.as_ref())),
        Err(error) => return Err(failure(error.code, &error.message)),
    };
    let result = result_of(answer)?;
    let text = now_text(&result);
    Ok(Done { document: result, text, notes: String::new(), json_notes: String::new() })
}

/// The `result` of an answer of the socket's form, or its error.
fn result_of(answer: Value) -> Result<Value, Failed> {
    if answer["ok"] == true { Ok(answer["result"].clone()) } else { Err(answer) }
}

fn now_text(result: &Value) -> String {
    let number = |name: &str| result[name].as_u64().unwrap_or(0);
    let (copied, present) = (number("blobsCopied"), number("blobsPresent"));
    format!(
        "set {} ({}): {} bytes, {} blobs ({copied} copied, {present} present); pruned {} sets\n",
        result["set"].as_str().unwrap_or(""),
        result["kind"].as_str().unwrap_or(""),
        number("bytes"),
        copied + present,
        number("pruned")
    )
}

/// The settings, the auth service of the direct path (the S3 secrets), the files service with the store that
/// `_file_store` names, and the set. The database is opened with the writer path, so the copy of the set has its WAL and
/// shared-memory files (a read-only open of a WAL database that has no `-shm` file is not used here).
async fn now_direct(given: &Given, public_url: Option<String>, app: Option<PathBuf>) -> Result<Value, Failed> {
    let registry = serve_settings::registry().map_err(|error| failure("storage", &error.message))?;
    let start = AuthStart {
        flags: public_url.iter().map(|url| ("http.publicUrl".to_string(), url.clone())).collect(),
        set: Vec::new(),
        env_file: given.env_file.clone(),
        config: given.config.clone(),
        no_config: false,
    };
    let mut layers = serve_settings::layers(&given.data, app.as_deref(), None, &start).map_err(|error| refused(&error))?;
    serve_settings::check(&layers, &registry).map_err(|error| refused(&error))?;
    crate::stored_settings::fall_back_core(&mut layers, &registry, &given.data, None);
    let settings = BackupSettings::resolve(&layers, &registry, &given.data).map_err(|error| refused(&error))?;
    let file_settings = FileSettings::resolve(&layers, &registry).map_err(|error| refused(&error))?;
    let direct = DirectInputs::new(&app, &public_url, &given.env_file, &given.config, registry);
    let auth = open_direct(&given.data, &direct).await.map_err(|error| storage(&error))??;
    let database = auth.database().clone();

    // The opens block (the probe of a bucket, the check of the store), so they run off the runtime.
    let service = {
        let (data, env, auth, database) = (given.data.clone(), layers.env.clone(), auth.clone(), database.clone());
        ferrobase_log::spawn_blocking(move || -> anyhow::Result<Arc<BackupService>> {
            let files = open_files(&data, &auth, &database, &file_settings)?;
            // `None`: the direct path loads no app, so the manifest holds a `null` schema version.
            BackupService::open(&settings, &data, database, files, &auth, &env, None)
        })
        .await
        .map_err(|_| failure("storage", "the backup could not be started"))?
        .map_err(|error| open_failure(&error))?
    };
    let made = service.run_now(Kind::Manual).await;
    // The service, its files and the database close before the caller lets go of the lock.
    drop(service);
    drop(auth);
    made.map(|result| json!({"ok": true, "result": result})).map_err(|error| failure(error.code, &error.message))
}

/// The files service of `<data>/files` with the store that the database records (the code of `serve`, with no sweep).
fn open_files(
    data: &Path,
    auth: &Arc<ferrobase_auth::Auth>,
    database: &Arc<Database>,
    settings: &FileSettings,
) -> anyhow::Result<Arc<Files>> {
    let root = data.join("files");
    let origin = auth.settings().public_origin();
    let (store, _start) = open_store(&settings.store, database, auth, &origin, &root)?;
    let files = Files::open(&root, database.clone(), Arc::new(MasterFileKey::of(auth)), settings.limits(), origin)
        .map_err(|error| anyhow!("cannot open the files service in {}: {}", root.display(), error.kind()))?;
    Ok(Arc::new(files.with_store(store)))
}

/// The layers of `given`, checked, and the backup settings. Reads the files and the env only: no lock, no database.
fn load_settings(given: &Given) -> Result<(Layers, BackupSettings), Failed> {
    let (registry, mut layers) = load_layers(given)?;
    serve_settings::check(&layers, &registry).map_err(|error| refused(&error))?;
    crate::stored_settings::fall_back_core(&mut layers, &registry, &given.data, None);
    let settings = BackupSettings::resolve(&layers, &registry, &given.data).map_err(|error| refused(&error))?;
    Ok((layers, settings))
}

/// The layers of `given` (the files and the env), with no check of any setting.
fn load_layers(given: &Given) -> Result<(Registry, Layers), Failed> {
    let registry = serve_settings::registry().map_err(|error| failure("storage", &error.message))?;
    let start =
        AuthStart { flags: Vec::new(), set: Vec::new(), env_file: given.env_file.clone(), config: given.config.clone(), no_config: false };
    let layers = serve_settings::layers(&given.data, None, None, &start).map_err(|error| refused(&error))?;
    Ok((registry, layers))
}

/// The env and the backup settings that a command needs for the place `from`. The sets before a migration are plain files
/// in the data directory: no backup setting is read, so a bad one cannot block the way back from a failed migration.
fn settings_for(given: &Given, from: SetPlace) -> Result<(EnvValues, BackupSettings), Failed> {
    match from {
        SetPlace::Target => load_settings(given).map(|(layers, settings)| (layers.env, settings)),
        SetPlace::PreMigration => load_layers(given).map(|(_, layers)| (layers.env, BackupSettings::default())),
    }
}

/// A target for reading, and the key that reads it.
struct Reading {
    target: Box<dyn Target>,
    key: Option<Arc<BackupKey>>,
    // Dropped after the target, which removes its spool inside it.
    _work: Option<Work>,
}

/// The private work directory of an S3 target (its lock and an empty spool: a read decrypts straight into its output).
enum Work {
    /// A list: a temp directory, so the list makes nothing in the data directory.
    Temp(tempfile::TempDir),
    /// A restore: `<data>/restore/work`, on the disk of the staging directory, never the system temp directory (ruling 4
    /// of the final review). Removed with `<data>/restore` when that is empty.
    InData(PathBuf),
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Work::InData(path) = self {
            // Best effort: a work directory that stays holds no data (the target removed its spool), and the next restore
            // removes the spools of owners that are gone.
            let _ = std::fs::remove_dir_all(&*path);
            if let Some(restore_dir) = path.parent() {
                let _ = std::fs::remove_dir(restore_dir);
            }
        }
    }
}

/// Where an S3 target of a command keeps its work directory.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkPlace {
    Temp,
    Data,
}

/// The target of `place`, opened for reading. An S3 target needs the backup key and the S3 secret from the env; the
/// messages name the env variable and hold no value.
fn open_reading(
    place: SetPlace,
    settings: &BackupSettings,
    env: &EnvValues,
    data: &Path,
    work_place: WorkPlace,
) -> Result<Reading, Failed> {
    let local = |root: &Path| {
        LocalTarget::open_read_only(root)
            .map(|target| Reading { target: Box::new(target), key: None, _work: None })
            .map_err(|error| backup_failure(&error))
    };
    if place == SetPlace::PreMigration {
        return local(&data.join("backups").join("pre-migration"));
    }
    match &settings.target {
        BackupTargetChoice::Local { dir } => {
            let checked = checked_dir(dir, data).map_err(|why| failure("invalid_request", &format!("backup.dir {why}")))?;
            local(&checked)
        }
        BackupTargetChoice::S3(config) => {
            let Some(key) = backup_key(env).map_err(|error| refused(&error))?.map(Arc::new) else {
                return Err(failure(
                    "invalid_request",
                    &format!("set {BACKUP_KEY_ENV} (base64url of 32 bytes) in the environment: the target is encrypted"),
                ));
            };
            let secret = EnvS3Secret::of(env);
            if !matches!(secret.secret(), Ok(Some(_))) {
                return Err(failure(
                    "invalid_request",
                    &format!(
                        "set {} in the environment: the S3 secret is read from the environment only",
                        Registry::env_name(S3_SECRET_KEY)
                    ),
                ));
            }
            let work = match work_place {
                WorkPlace::Temp => Work::Temp(temp_work()?),
                WorkPlace::Data => Work::InData(data.join("restore").join("work")),
            };
            let work_path = match &work {
                Work::Temp(dir) => dir.path().to_path_buf(),
                Work::InData(path) => path.clone(),
            };
            let target = S3Target::new(config.as_ref().clone(), secret, Arc::new(SystemClock), key.clone(), &work_path)
                .map_err(|error| backup_failure(&error))?;
            Ok(Reading { target: Box::new(target), key: Some(key), _work: Some(work) })
        }
    }
}

/// The temporary work directory of a list (mode 0700: the work rule of the S3 target refuses a directory that others can
/// open).
fn temp_work() -> Result<tempfile::TempDir, Failed> {
    crate::private_temp::private_tempdir("ferrobase-backup-")
        .map_err(|error| failure("storage", &format!("cannot make a private work directory: {:?}", error.kind())))
}

/// The backup owner id of the database of `data`, read with a connection that changes nothing and makes no file: `None`
/// when the directory has no database, `Some(None)` for a database that made no set yet.
fn owner_id_of(data: &Path) -> Result<Option<Option<String>>, Failed> {
    // The operator may reach the data directory through a link (a temp directory is one on macOS), and SQLite's no-follow
    // open refuses a link in any directory of the path. The directory is resolved here; a link at `db` or at the file is
    // still refused.
    let Ok(real) = std::fs::canonicalize(data) else { return Ok(None) };
    let file = database_file(&real.join("db"));
    if std::fs::symlink_metadata(&file).is_err() {
        return Ok(None);
    }
    let unreadable = || backup_failure(&BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR));
    let connection = ferrobase_data::connection::open_unchanged(&file, true).map_err(|_| unreadable())?;
    ferrobase_data::backup_owner_id_of(&connection).map(Some).map_err(|_| unreadable())
}

/// `list`: the target itself, through the read-only view, whether or not a server runs. The server's own list refuses
/// while a set runs, holds back a damaged set, and knows no `--config`.
async fn list(given: &Given, from: SetPlace) -> Result<Done, Failed> {
    let sets = list_direct(given, from).await?;
    let text: String = sets.iter().map(list_line).collect();
    Ok(Done { document: json!({"sets": sets}), text, notes: String::new(), json_notes: String::new() })
}

async fn list_direct(given: &Given, from: SetPlace) -> Result<Vec<Value>, Failed> {
    // The sets before a migration are plain files in the data directory: no settings, no env, no key are needed.
    let (env, settings) = match from {
        SetPlace::Target => {
            let (layers, settings) = load_settings(given)?;
            (layers.env, settings)
        }
        SetPlace::PreMigration => (EnvValues::default(), BackupSettings::default()),
    };
    let data = given.data.clone();
    let reading = ferrobase_log::spawn_blocking({
        let data = data.clone();
        move || open_reading(from, &settings, &env, &data, WorkPlace::Temp)
    })
    .await
    .map_err(|_| failure("internal", "a backup task stopped on an internal fault"))??;
    let target = reading.target.as_ref();
    let key = reading.key.as_deref();
    let own = ferrobase_log::spawn_blocking(move || owner_id_of(&data))
        .await
        .map_err(|_| failure("internal", "a backup task stopped on an internal fault"))??;
    // A read, never a claim: a target with no owner stays as it is. A target of another deployment is refused, so a list
    // does not show its sets as ours; a data directory with no database (before a restore) lists any target.
    if let (Some(own), Some(owner)) = (own, read_owner(target).await.map_err(|error| backup_failure(&error))?)
        && own.as_deref() != Some(owner.as_str())
    {
        return Err(backup_failure(&BackupError::OtherOwner));
    }
    let mut sets = Vec::new();
    for (id, sealed) in target.sets().await.map_err(|error| backup_failure(&error))? {
        if !sealed {
            continue;
        }
        match read_sealed_manifest(target, &id, key).await {
            Ok(manifest) => {
                let bytes: u64 = manifest.parts.iter().map(|part| part.bytes).sum();
                let blobs = manifest.parts.iter().find(|part| part.name == "blobs.txt").and_then(|part| part.count).unwrap_or(0);
                let missing = ferrobase_backup::restore::missing_blobs(&manifest);
                sets.push(json!({"id": id.as_str(), "kind": manifest.kind.as_str(), "at": manifest.at, "bytes": bytes, "blobs": blobs, "blobsMissing": missing, "status": "ok"}));
            }
            // The key is wrong or missing for the whole target: that is the answer, not a damaged set.
            Err(error @ (BackupError::WrongKey | BackupError::NoKey)) => return Err(backup_failure(&error)),
            Err(_) => sets.push(json!({"id": id.as_str(), "kind": id.kind().as_str(), "status": "damaged"})),
        }
    }
    Ok(sets)
}

/// `<id>  <kind>  <UTC time>  <bytes> bytes  <blobs> blobs`, or `<id>  <kind>  <UTC time>  damaged`.
fn list_line(set: &Value) -> String {
    let id = set["id"].as_str().unwrap_or("");
    let kind = set["kind"].as_str().unwrap_or("");
    let when = stamp_text(id);
    if set["status"] == "damaged" {
        return format!("{id}  {kind}  {when}  damaged\n");
    }
    let lost = set["blobsMissing"].as_u64().unwrap_or(0);
    let lost = if lost > 0 { format!("  {lost} blobs lost before the set") } else { String::new() };
    format!("{id}  {kind}  {when}  {} bytes  {} blobs{lost}\n", set["bytes"].as_u64().unwrap_or(0), set["blobs"].as_u64().unwrap_or(0))
}

/// The UTC time of a set id (`YYYYMMDDTHHMMSSZ-...`) as `YYYY-MM-DDTHH:MM:SSZ`. The id passed its form check.
fn stamp_text(id: &str) -> String {
    match (id.get(0..4), id.get(4..6), id.get(6..8), id.get(9..11), id.get(11..13), id.get(13..15)) {
        (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) => {
            format!("{year}-{month}-{day}T{hour}:{minute}:{second}Z")
        }
        _ => String::new(),
    }
}

/// `restore`: refused beside a server; the set argument is checked by its form before it is used; the lock goes last.
async fn restore_set(given: &Given, set: &str, from: SetPlace, replace: bool) -> Result<Done, Failed> {
    secure_data(&given.data)?;
    let lock = match control::reach(&given.data) {
        Ok(Reach::Direct(lock)) => lock,
        Ok(Reach::Socket(_)) => {
            return Err(failure("server_running", "a server runs on this data directory: stop it, then run the command again"));
        }
        Ok(Reach::Unreachable { cause }) => return Err(unreachable_answer(cause.as_ref())),
        Err(error) => return Err(failure(error.code, &error.message)),
    };
    let done = restore_locked(given, set, from, replace).await;
    drop(lock);
    done
}

async fn restore_locked(given: &Given, set: &str, from: SetPlace, replace: bool) -> Result<Done, Failed> {
    // The text of a bad argument is not echoed: it could be a path.
    let Some(set) = SetId::parse(set) else {
        return Err(failure("invalid_request", "the set argument is a name that is not a set id; `ferrobase backup list` shows the ids"));
    };
    let data = given.data.clone();
    let (env, settings) = settings_for(given, from)?;
    let reading = {
        let (env, data) = (env.clone(), data.clone());
        ferrobase_log::spawn_blocking(move || open_reading(from, &settings, &env, &data, WorkPlace::Data))
            .await
            .map_err(|_| failure("internal", "a backup task stopped on an internal fault"))??
    };
    let mut notes = format!(
        "the restore replaces the database of {}; the blobs are added to {}/files; secret.key and .env are not in a set\n",
        data.display(),
        data.display()
    );
    if replace {
        notes.push_str(&format!("the old database goes to {}/replaced/\n", data.display()));
    }
    notes.push_str(&format!("an old {}/backups goes to {}/replaced/ too\n", data.display(), data.display()));
    // Before the work, so that an operator sees what the restore does while it runs (a large set takes long).
    eprint!("{notes}");
    let parts = backup_parts();
    let report = restore(RestoreArgs {
        target: reading.target.as_ref(),
        set,
        data: &data,
        replace,
        pre_migration: from == SetPlace::PreMigration,
        key: reading.key.as_deref(),
        parts: &parts,
        at_ms: SystemClock.now_ms(),
    })
    .await
    .map_err(|error| backup_failure(&error))?;
    drop(reading);

    let fit = {
        let data = data.clone();
        // A sealed value of a Rust package is a wrapped secret too (ruling R8 of plan mail-1b).
        let check = move || {
            let wrapped = crate::rust_packages::wrapped_tables().map_err(|error| ferrobase_auth::AuthError::storage(error.to_string()))?;
            key_fits(&data, &env, &database_file(&data.join("db")), &wrapped)
        };
        match ferrobase_log::spawn_blocking(check).await {
            Ok(Ok(fit)) => fit,
            // The restore is done; a key that cannot be checked gets the warning, which is the safe word. The kind of the
            // fault is logged (it holds no key byte).
            Ok(Err(error)) => {
                tracing::warn!(
                    event = "backup_restore_key_check",
                    code = error.code,
                    "backup_restore_key_check: the master key could not be checked"
                );
                KeyFit::OtherKey
            }
            Err(_) => {
                tracing::warn!(
                    event = "backup_restore_key_check",
                    code = "internal",
                    "backup_restore_key_check: the master key check stopped"
                );
                KeyFit::OtherKey
            }
        }
    };
    let (word, key_text) = key_words(fit);
    let replaced = report.replaced.as_ref().map(|path| path.display().to_string());
    let document = json!({
        "set": report.set.as_str(),
        "kind": report.kind.as_str(),
        "databaseId": report.new_database_id,
        "blobs": report.blobs,
        "blobsRestored": report.blobs_restored,
        "blobsPresent": report.blobs_present,
        "blobsMissing": report.blobs_missing,
        "replaced": replaced,
        "masterKey": word,
    });
    let mut text = format!(
        "restored {} ({}): {} blobs ({} restored, {} present); new database id {}\n{key_text}\n{OLD_TARGET_NOTICE}\n",
        report.set.as_str(),
        report.kind.as_str(),
        report.blobs,
        report.blobs_restored,
        report.blobs_present,
        report.new_database_id
    );
    if report.blobs_missing > 0 {
        text.push_str(&format!(
            "{} blobs were lost before the set was made: their files are missing (see the log)\n",
            report.blobs_missing
        ));
    }
    if let Some(path) = &replaced {
        if replace {
            text.push_str(&format!("the old database is in {path}/db\n"));
        }
        if report.backups_moved {
            text.push_str(&format!("the old sets of {}/backups are in {path}/backups\n", data.display()));
        }
    }
    let json_notes = text_after_first_line(&text);
    // The notice went to stderr before the work, so `notes` is empty here.
    Ok(Done { document, text, notes: String::new(), json_notes })
}

/// The text without its first line (the first line is the result, which `--json` gives as a document).
fn text_after_first_line(text: &str) -> String {
    text.split_once('\n').map_or_default(|(_, rest)| rest.to_string())
}

/// The word of the JSON answer and the text for the master key of the restored directory (ruling 19).
fn key_words(fit: KeyFit) -> (&'static str, String) {
    match fit {
        KeyFit::Fits => ("fits", "The master key of this data directory fits the restored database.".to_string()),
        KeyFit::NoWrappedSecrets => {
            ("no_wrapped_secrets", "The restored database holds no wrapped secret: any master key fits.".to_string())
        }
        KeyFit::NoKey => ("missing", format!("This data directory has no master key yet. {KEY_LOSS_WARNING}")),
        KeyFit::OtherKey => {
            ("other", format!("The master key of this data directory is not the key of the restored database. {KEY_LOSS_WARNING}"))
        }
    }
}

/// `new-key`: one key on stdout, the guidance on stderr. The key goes nowhere else: no file, no log line.
fn new_key() -> Outcome {
    match BackupKey::generate() {
        Ok((_key, text)) => Outcome {
            code: 0,
            stdout: format!("{BACKUP_KEY_ENV}={}\n", text.as_str()),
            stderr: "keep this key apart from the backups: a lost key loses each S3 set\n".to_string(),
        },
        Err(error) => Outcome { code: 1, stdout: String::new(), stderr: format!("error: {}: {error}\n", error.code()) },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_work_directory_of_a_list_is_private() {
        let Ok(work) = super::temp_work() else { panic!("no work directory") };
        assert_eq!(crate::private_temp::mode_of(work.path()), 0o700);
    }
}
