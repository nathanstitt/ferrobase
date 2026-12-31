//! The backup service of a server (plan 1e-6, ruling 20 and 21): one set at a time, the scheduled sets, and the control
//! ops `backup.now` and `backup.list`.
//!
//! One mutex of the process covers each set and its prune, from the first byte of the set to the last step of the prune:
//! the prune treats a set with no seal as dead, so no writer may run beside it. `backup.now` takes the same mutex with a
//! try, and answers `backup_running` when it is held. A failed set is one `error` line with the fields `event`, `kind`
//! and `code`: the text of the error never reaches a log line, and no line holds a key, a secret or a hash.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use anyhow::{Context as _, anyhow};
use ferrobase_auth::control::{ExtraFuture, ExtraOps};
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_backup::copy::open_source;
use ferrobase_backup::manifest::Kind;
use ferrobase_backup::parts::BackupParts;
use ferrobase_backup::target::{LocalTarget, Target, read_owner};
use ferrobase_backup::writer::{SetSource, write_set};
use ferrobase_backup::{BackupError, BackupKey, S3Target, prune, read_sealed_manifest};
use ferrobase_config::EnvValues;
use ferrobase_data::files::Files;
use ferrobase_data::{Clock, Database, database_file};
use ferrobase_js::CronSpec;
use ferrobase_s3::{S3Config, S3Secret};
use serde_json::{Value, json};

use crate::backup_settings::{
    BACKUP_KEY_ENV, BackupSettings, BackupTargetChoice, S3_SECRET_KEY, backup_key, checked_dir, missing_secret_message,
};
use crate::store_service::AuthS3Secret;

/// The parts of this binary (ruling 13): empty today. `serve` and `ferrobase backup restore` both call this one function,
/// so a restore with no server knows the parts.
#[must_use]
pub fn backup_parts() -> BackupParts {
    BackupParts::default()
}

/// Where the sets go.
enum Held {
    /// A directory. It is opened at each run (its lock is per run), so `backup list` of the CLI can read it between runs.
    Local(PathBuf),
    /// A bucket. The target lives as long as the service: its spool and its lock go with it.
    S3(Arc<S3Target>),
    /// An S3 target with no schedule and no backup key or no S3 secret: the start goes on (ruling 16 asks for them only
    /// with a schedule), and `backup.now` and `backup.list` answer with this text, which names what is missing.
    NotReady(String),
}

/// The target of one run.
enum Opened {
    Local(LocalTarget),
    S3(Arc<S3Target>),
}

impl Opened {
    fn target(&self) -> &dyn Target {
        match self {
            Opened::Local(target) => target,
            Opened::S3(target) => target.as_ref(),
        }
    }
}

/// The schema version of the current generation of `serve`; `None` when the server stops.
pub(crate) type SchemaSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The backup service of a server (ruling 20).
pub struct BackupService {
    held: Held,
    keep: usize,
    schedule: Option<CronSpec>,
    data: PathBuf,
    database: Arc<Database>,
    files: Arc<Files>,
    key: Option<Arc<BackupKey>>,
    parts: BackupParts,
    /// The schema version of the app that the server serves; `None` on the direct path of the CLI, which loads no app (the
    /// manifest then holds `null`).
    schema_version: Option<String>,
    /// The schema version of the current generation of `serve`, read at each set (plan 4c: an operation changes it); it
    /// wins over `schema_version`.
    schema_source: std::sync::OnceLock<SchemaSource>,
    /// One set (and its prune) at a time. It is tried by a run, never waited for; only the stop waits for it. The guard
    /// moves into the task of the set (see `run_now`), so it is held until the set and its blocking copy end.
    run: Arc<tokio::sync::Mutex<()>>,
    /// Set by the stop of the server and never reset: the copy of the database ends within one step, the blob loop at its
    /// next blob, and no later set starts.
    cancel: Arc<AtomicBool>,
    /// The count of the runs that ended, `ok` or failed.
    runs: tokio::sync::watch::Sender<u64>,
    /// This service, for the task of a set.
    this: Weak<BackupService>,
}

/// The error of a backup that is busy.
fn running() -> AuthError {
    AuthError::new("backup_running", 409, "a backup runs now; try again when it ends")
}

/// The answer of a failed set or list: the fixed text of the error, which holds no secret (ruling 24).
fn failed(error: &BackupError) -> AuthError {
    AuthError::new("backup_failed", 500, error.to_string())
}

impl BackupService {
    /// Opens the target and checks it (an S3 target: the key, the secret, the probe). Synchronous: the start holds the lock
    /// of the data directory.
    ///
    /// # Errors
    /// A start that must stop: a local directory that cannot be used, a backup key that is not valid, an S3 target with a
    /// schedule and no backup key or no secret, or a bucket that refuses the probe. Each message names the key or the env
    /// name, never a value. An S3 target with no schedule and no key or no secret is no stop: the service answers
    /// `backup_not_ready` to a set or a list.
    pub fn open(
        settings: &BackupSettings,
        data: &Path,
        database: Arc<Database>,
        files: Arc<Files>,
        auth: &Arc<Auth>,
        env: &EnvValues,
        schema_version: Option<String>,
    ) -> anyhow::Result<Arc<BackupService>> {
        let secret: Arc<dyn S3Secret> = AuthS3Secret::of(auth, S3_SECRET_KEY);
        BackupService::open_with_secret(settings, data, database, files, secret, env, schema_version)
    }

    /// Each later set names the schema version that `source` gives at its start (the live generation of `serve`, which an
    /// operation changes; plan 4c). Set one time, at the start; a second call changes nothing.
    pub(crate) fn set_schema_source(&self, source: SchemaSource) {
        let _ = self.schema_source.set(source);
    }

    /// As [`BackupService::open`], with the S3 secret given (the tests give a fixed one: the secret keys of a test auth
    /// service do not hold `backup.s3.secretAccessKey`).
    ///
    /// # Errors
    /// As [`BackupService::open`].
    pub fn open_with_secret(
        settings: &BackupSettings,
        data: &Path,
        database: Arc<Database>,
        files: Arc<Files>,
        secret: Arc<dyn S3Secret>,
        env: &EnvValues,
        schema_version: Option<String>,
    ) -> anyhow::Result<Arc<BackupService>> {
        let (held, key) = match &settings.target {
            BackupTargetChoice::Local { dir } => {
                // The rule of `backup.dir` holds here too (a caller may not have resolved it), and the checked path is the
                // one that is opened.
                let checked = checked_dir(dir, data).map_err(|why| anyhow!("backup.dir {why}"))?;
                // One check that the directory opens; the lock is let go at once.
                LocalTarget::open(&checked).map_err(|error| anyhow!("backup.dir cannot be used: {error}"))?;
                // `start` already refused a bad key; a local target uses the key only to read an encrypted set.
                (Held::Local(dir.clone()), backup_key(env)?.map(Arc::new))
            }
            BackupTargetChoice::S3(config) => {
                let key = backup_key(env)?.map(Arc::new);
                // A secret that does not open is as one that is not there.
                let present = matches!(secret.secret(), Ok(Some(_)));
                match (key, present) {
                    (Some(key), true) => {
                        let target = open_s3(config, secret, &database, &key, data)?;
                        (Held::S3(Arc::new(target)), Some(key))
                    }
                    (key, present) => {
                        // A schedule needs the key and the secret at the start; with no schedule only a set or a list does.
                        // The rules are those that the settings screen checks before it writes a value.
                        settings.start_key(env)?;
                        settings.start_secret(present)?;
                        let missing = match key {
                            None => format!(
                                "set {BACKUP_KEY_ENV} (base64url of 32 bytes; `ferrobase backup new-key` makes one) for backup.target = s3"
                            ),
                            Some(_) => missing_secret_message(),
                        };
                        tracing::warn!(
                            event = "backup_not_ready",
                            "backup_not_ready: the S3 backup target has no backup key or no S3 secret; `backup now` needs them"
                        );
                        (Held::NotReady(missing), None)
                    }
                }
            }
        };
        Ok(BackupService::holding(held, settings.keep, settings.cron(), key, data, database, files, schema_version))
    }

    /// The service of a start that cannot use the stored S3 secret: no scheduled backup in this run, and `backup.now` and
    /// `backup.list` answer `backup_not_ready`. A bad key of the deployment still stops the start.
    ///
    /// # Errors
    /// A backup key that is not valid, or no backup key with a schedule.
    pub fn without_stored_secret(
        settings: &BackupSettings,
        data: &Path,
        database: Arc<Database>,
        files: Arc<Files>,
        env: &EnvValues,
        schema_version: Option<String>,
    ) -> anyhow::Result<Arc<BackupService>> {
        backup_key(env)?;
        settings.start_key(env)?;
        let held = Held::NotReady(format!("the start cannot use the stored {S3_SECRET_KEY}: set it again and restart"));
        Ok(BackupService::holding(held, settings.keep, None, None, data, database, files, schema_version))
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of the service that the two openers give")]
    fn holding(
        held: Held,
        keep: usize,
        schedule: Option<CronSpec>,
        key: Option<Arc<BackupKey>>,
        data: &Path,
        database: Arc<Database>,
        files: Arc<Files>,
        schema_version: Option<String>,
    ) -> Arc<BackupService> {
        Arc::new_cyclic(|this| BackupService {
            held,
            keep,
            schedule,
            data: data.to_path_buf(),
            database,
            files,
            key,
            parts: backup_parts(),
            schema_version,
            schema_source: std::sync::OnceLock::new(),
            run: Arc::new(tokio::sync::Mutex::new(())),
            cancel: Arc::new(AtomicBool::new(false)),
            runs: tokio::sync::watch::channel(0).0,
            this: this.clone(),
        })
    }

    /// True when the service has a time for a scheduled set.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn has_schedule(&self) -> bool {
        self.schedule.is_some()
    }

    /// The count of the finished runs (`ok` or failed).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn runs(&self) -> tokio::sync::watch::Receiver<u64> {
        self.runs.subscribe()
    }

    /// One set of `kind` and its prune.
    ///
    /// # Errors
    /// `backup_running` when a set runs; `stopping` after the stop; `backup_failed` (with the fixed text of the error)
    /// when the set or the prune fails.
    pub async fn run_now(&self, kind: Kind) -> Result<Value, AuthError> {
        self.ready()?;
        let Ok(guard) = self.run.clone().try_lock_owned() else { return Err(running()) };
        // After the guard: `end` sets the flag and then takes the mutex, so a run that holds the guard before `end`'s lock
        // is waited for, and a run that comes later sees the flag.
        if self.cancel.load(Ordering::SeqCst) {
            return Err(AuthError::new("stopping", 503, "the server stops; no backup starts"));
        }
        let Some(service) = self.this.upgrade() else { return Err(failed(&BackupError::Internal)) };
        // The set runs in a task of its own that holds the guard: a caller that is dropped (a closed control connection, an
        // aborted schedule) does not drop the set in the middle, and the mutex stays held until the set and its blocking
        // copy have ended. The stop waits for the mutex.
        let task = ferrobase_log::spawn(async move {
            let _guard = guard;
            let done = service.run_locked(kind).await;
            service.runs.send_modify(|count| *count += 1);
            match done {
                Ok(answer) => Ok(answer),
                Err(error) => {
                    if matches!(error, BackupError::Cancelled) {
                        tracing::info!(event = "backup_cancelled", kind = kind.as_str(), "backup_cancelled: the server stops");
                    } else {
                        // The one site that Sentry sees (fact F29): the static message, and the fields of the allow list.
                        tracing::error!(event = "backup_failed", kind = kind.as_str(), code = error.code(), "a backup failed");
                    }
                    Err(failed(&error))
                }
            }
        });
        task.await.unwrap_or_else(|_| Err(failed(&BackupError::Internal)))
    }

    /// The sealed sets of the target: `{sets: [{id, kind, at, bytes, blobs}]}`, in id order. It reads sealed sets only, so
    /// an S3 target answers while a set is written. A local target is locked by the run (its lock covers the work files),
    /// so it answers `backup_running` while a set runs.
    ///
    /// # Errors
    /// `backup_running` when a set runs on a local target; `backup_failed` when the target cannot be read or belongs to
    /// another database.
    pub async fn list(&self) -> Result<Value, AuthError> {
        self.ready()?;
        let _running = match &self.held {
            Held::Local(_) => Some(self.run.try_lock().map_err(|_| running())?),
            Held::S3(_) | Held::NotReady(_) => None,
        };
        self.list_locked().await.map_err(|error| failed(&error))
    }

    /// `backup_not_ready` with the text that names the missing key or secret of an S3 target with no schedule.
    fn ready(&self) -> Result<(), AuthError> {
        match &self.held {
            Held::NotReady(missing) => Err(AuthError::new("backup_not_ready", 409, missing.clone())),
            Held::Local(_) | Held::S3(_) => Ok(()),
        }
    }

    async fn open_target(&self) -> Result<Opened, BackupError> {
        match &self.held {
            Held::S3(target) => Ok(Opened::S3(target.clone())),
            // `ready` refused it before.
            Held::NotReady(_) => Err(BackupError::NoKey),
            Held::Local(dir) => {
                // The rule of `backup.dir` at each run (a link may have appeared since the start); the checked path is the
                // path that is opened.
                let dir = checked_dir(dir, &self.data).map_err(|_| BackupError::UnsafeTarget)?;
                let opening = ferrobase_log::spawn_blocking(move || LocalTarget::open(&dir));
                Ok(Opened::Local(opening.await.map_err(|_| BackupError::Internal)??))
            }
        }
    }

    /// The backup owner id of the database (the owner that the target must have), made on the writer at the first set. It
    /// is not the database id: a data step, an unclean stop and `ferrobase data new-id` keep it.
    async fn owner_id(&self) -> Result<String, BackupError> {
        let database = self.database.clone();
        let made = ferrobase_log::spawn_blocking(move || database.with_writer(|conn| ferrobase_data::ensure_backup_owner_id(conn)))
            .await
            .map_err(|_| BackupError::Internal)?;
        match made {
            Ok(Ok(owner)) => Ok(owner),
            Ok(Err(ferrobase_data::BackupOwnerError::Random(_))) => Err(BackupError::Random),
            Ok(Err(_)) | Err(_) => Err(BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR)),
        }
    }

    /// The backup owner id of the database, read and never made (for a list): `None` before the first set.
    async fn read_owner_id(&self) -> Result<Option<String>, BackupError> {
        let database = self.database.clone();
        ferrobase_log::spawn_blocking(move || database.backup_owner_id().map_err(|_| BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR)))
            .await
            .map_err(|_| BackupError::Internal)?
    }

    /// The connection of the copy (its own, read only).
    async fn source_connection(&self) -> Result<rusqlite::Connection, BackupError> {
        let file = database_file(&self.data.join("db"));
        ferrobase_log::spawn_blocking(move || open_source(&file)).await.map_err(|_| BackupError::Internal)?
    }

    async fn run_locked(&self, kind: Kind) -> Result<Value, BackupError> {
        let opened = self.open_target().await?;
        let target = opened.target();
        // Before the copy: the copy then holds the id too.
        let owner = self.owner_id().await?;
        let connection = self.source_connection().await?;
        let schema_version = match self.schema_source.get() {
            Some(source) => source(),
            None => self.schema_version.clone(),
        };
        let source = SetSource {
            database: connection,
            files: Some(&self.files),
            parts: &self.parts,
            kind,
            at_ms: self.database.now_ms(),
            binary: env!("CARGO_PKG_VERSION"),
            schema_version: schema_version.as_deref(),
            key_check: target.key_check(),
            owner: &owner,
        };
        let report = write_set(target, source, &self.cancel).await?;
        let pruned = prune(target, self.keep, Some(&report.set), self.key.as_deref(), &owner).await?;
        Ok(json!({
            "set": report.set.as_str(),
            "kind": kind.as_str(),
            "target": target.describe(),
            "blobsCopied": report.blobs_copied,
            "blobsPresent": report.blobs_present,
            "bytes": report.bytes,
            "pruned": pruned.sets_deleted + pruned.unsealed_deleted,
        }))
    }

    async fn list_locked(&self) -> Result<Value, BackupError> {
        let opened = self.open_target().await?;
        let target = opened.target();
        let own = self.read_owner_id().await?;
        // A read of a target that another deployment owns shows nothing of it (a deployment that made no set yet owns no
        // target).
        if read_owner(target).await?.is_some_and(|owner| own.as_deref() != Some(owner.as_str())) {
            return Err(BackupError::OtherOwner);
        }
        sets_json(target, self.key.as_deref()).await
    }
}

/// `{sets: [{id, kind, at, bytes, blobs}]}` of the sealed sets of `target`, in id order.
async fn sets_json(target: &dyn Target, key: Option<&BackupKey>) -> Result<Value, BackupError> {
    let mut sets = Vec::new();
    for (id, sealed) in target.sets().await? {
        if !sealed {
            continue;
        }
        match read_sealed_manifest(target, &id, key).await {
            Ok(manifest) => {
                let bytes: u64 = manifest.parts.iter().map(|part| part.bytes).sum();
                let blobs = manifest.parts.iter().find(|part| part.name == "blobs.txt").and_then(|part| part.count).unwrap_or(0);
                sets.push(json!({"id": id.as_str(), "kind": manifest.kind.as_str(), "at": manifest.at, "bytes": bytes, "blobs": blobs}));
            }
            // A set that does not check is left out of the list, and the line says why (a code, never a name).
            Err(error) => {
                tracing::warn!(event = "backup_list_skipped", code = error.code(), "backup_list_skipped: a set does not check");
            }
        }
    }
    Ok(json!({"sets": sets}))
}

/// The sets of `<data>/backups/pre-migration`, as [`BackupService::list`] gives them. It reads only: it takes no lock and
/// makes no directory, so it works beside a start that writes a set.
///
/// # Errors
/// `backup_failed` when the directory cannot be read.
pub(crate) async fn list_pre_migration(data: &Path) -> Result<Value, AuthError> {
    let root = data.join("backups").join("pre-migration");
    let opened = ferrobase_log::spawn_blocking(move || LocalTarget::open_read_only(&root))
        .await
        .map_err(|_| failed(&BackupError::Internal))?
        .map_err(|error| failed(&error))?;
    sets_json(&opened, None).await.map_err(|error| failed(&error))
}

/// The S3 target, checked (the probe of 1e-5; the caller checked the secret). The probe runs on a target of its own: the
/// client of a probe lives on a short runtime, and the service gets a client for the main runtime.
fn open_s3(
    config: &S3Config,
    secret: Arc<dyn S3Secret>,
    database: &Arc<Database>,
    key: &Arc<BackupKey>,
    data: &Path,
) -> anyhow::Result<S3Target> {
    let work = data.join("backups").join("work");
    private_dir(&data.join("backups"))?;
    let make = || {
        S3Target::new(config.clone(), secret.clone(), database.clock(), key.clone(), &work)
            .map_err(|error| anyhow!("the backup target cannot be made: {error}"))
    };
    probe(&make()?, config)?;
    make()
}

/// `dir`, made with the mode 0700 when it is absent.
fn private_dir(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).with_context(|| format!("cannot make {}", dir.display()))
}

/// The probe refused the target. A type of its own, so that the start names the kind of a failed open with no text of it.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// The kind of an error of [`BackupService::open`], for a log line: the text of the error is not written there.
pub(crate) fn open_failure_kind(error: &anyhow::Error) -> &'static str {
    if error.is::<Refused>() { "backup_target_refused" } else { "backup_open_failed" }
}

/// One HEAD of the bucket on a runtime of its own: a refusal stops the start, an outage does not.
fn probe(target: &S3Target, config: &S3Config) -> anyhow::Result<()> {
    let probed = std::thread::scope(|scope| {
        ferrobase_log::spawn_scoped(scope, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| anyhow!("cannot start the probe of the backup target"))?;
            Ok::<_, anyhow::Error>(runtime.block_on(target.probe()))
        })
        .join()
        .map_err(|_| anyhow!("the probe of the backup target panicked"))?
    })?;
    let Err(error) = probed else { return Ok(()) };
    let (bucket, endpoint) = (config.bucket(), config.endpoint().as_str());
    match &error {
        // A 3xx (the client follows none), a 4xx but a time-out or a rate limit, is a wrong configuration, not an outage.
        BackupError::S3 { code: "status", status: Some(300..=399 | 400..=407 | 409..=428 | 430..=499) } => Err(Refused(format!(
            "backup_target_refused: the S3 service refused the bucket {bucket} at {endpoint}; check backup.s3.accessKeyId, backup.s3.secretAccessKey, backup.s3.bucket and backup.s3.endpoint"
        ))
        .into()),
        BackupError::S3 { code: "bad_answer" | "no_credentials", .. } => Err(Refused(format!(
            "backup_target_refused: the bucket {bucket} at {endpoint} gave no answer that the backup can use; check backup.s3.endpoint and backup.s3.secretAccessKey"
        ))
        .into()),
        _ => {
            tracing::warn!(
                event = "backup_target_unreachable",
                code = error.code(),
                "backup_target_unreachable: the backup target did not answer; the server starts and a set tries again at its time"
            );
            Ok(())
        }
    }
}

/// The stop of the backups, and the task of the schedule. `end` sets the stop flag (never reset), aborts the schedule task,
/// and then waits for the mutex of the sets: a set that runs (of the schedule or of the socket) ends first, cut at its next
/// step or blob, so no set writes when the database closes and the lock of the data directory is let go. A set that was
/// cut has no seal, so no list shows it and the next prune deletes it.
pub struct BackupGuard {
    handle: Option<tokio::task::JoinHandle<()>>,
    service: Arc<BackupService>,
}

impl BackupGuard {
    /// Ends the backups: no set starts after this call, and it returns when the set that runs has ended.
    pub async fn end(mut self) {
        self.service.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.abort();
            // An aborted task gives a cancelled join; the set that it ran is a task of its own (see `run_now`).
            let _ = handle.await;
        }
        // The guard of a set lives in the task of the set, which also owns its blocking copy.
        drop(self.service.run.lock().await);
    }
}

impl Drop for BackupGuard {
    fn drop(&mut self) {
        // An exit of the start, with no `end`: no set starts, and the schedule stops.
        self.service.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = &self.handle {
            handle.abort();
        }
    }
}

/// Starts the schedule task, which waits on `clock` for each time of `backup.schedule` (UTC). It has no task when the
/// service has no schedule. A time that passed while the server was stopped is not made up. The next time is computed
/// after each set, so a set that runs longer than the interval skips the times inside it.
pub fn start_schedule(service: &Arc<BackupService>, clock: Arc<dyn Clock>) -> BackupGuard {
    if service.schedule.is_none() {
        return BackupGuard { handle: None, service: service.clone() };
    }
    let task_service = service.clone();
    let handle = ferrobase_log::spawn(async move {
        let service = task_service;
        while let Some(at) = service.schedule.as_ref().and_then(|spec| spec.next_after(clock.now_ms())) {
            // A wait can end before its time (the contract of `Clock::sleep_until`: the wall clock can step back).
            while clock.now_ms() < at {
                clock.sleep_until(at).await;
            }
            if let Err(error) = service.run_now(Kind::Scheduled).await
                && error.code == "backup_running"
            {
                tracing::warn!(event = "backup_skipped", "backup_skipped: a backup runs; this time is skipped");
            }
        }
    });
    BackupGuard { handle: Some(handle), service: service.clone() }
}

/// The control ops `backup.now` and `backup.list`.
pub struct BackupOps(pub Arc<BackupService>);

/// `{}` or no arguments.
fn no_args(op: &str, args: &Value) -> Result<(), AuthError> {
    if args.is_null() || args.as_object().is_some_and(serde_json::Map::is_empty) {
        Ok(())
    } else {
        Err(AuthError::new("invalid_request", 400, format!("the op {op} takes no arguments")))
    }
}

impl ExtraOps for BackupOps {
    fn names(&self) -> &'static [&'static str] {
        &["backup.now", "backup.list"]
    }

    fn run<'a>(&'a self, _actor: &'a Actor, op: &'a str, args: Value) -> ExtraFuture<'a> {
        Box::pin(async move {
            no_args(op, &args)?;
            match op {
                "backup.now" => self.0.run_now(Kind::Manual).await,
                "backup.list" => self.0.list().await,
                _ => Err(AuthError::new("unknown_op", 400, "this server has no such op")),
            }
        })
    }
}
