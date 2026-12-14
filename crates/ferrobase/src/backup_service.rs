//! The backup service of a server (plan 1e-6, ruling 20 and 21): one set at a time, the scheduled sets, and the control
//! ops `backup.now` and `backup.list`.
//!
//! One mutex of the process covers each set and its prune, from the first byte of the set to the last step of the prune:
//! the prune treats a set with no seal as dead, so no writer may run beside it. `backup.now` takes the same mutex with a
//! try, and answers `backup_running` when it is held. A failed set is one `error` line with the fields `event`, `kind`
//! and `code`: the text of the error never reaches a log line, and no line holds a key, a secret or a hash.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, anyhow, bail};
use ferrobase_auth::control::{ExtraFuture, ExtraOps};
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_backup::copy::open_source;
use ferrobase_backup::manifest::Kind;
use ferrobase_backup::parts::BackupParts;
use ferrobase_backup::target::{LocalTarget, Target};
use ferrobase_backup::writer::{SetSource, write_set};
use ferrobase_backup::{BackupError, BackupKey, S3Target, prune, read_sealed_manifest};
use ferrobase_config::{EnvValues, Registry};
use ferrobase_data::files::Files;
use ferrobase_data::{Clock, Database, database_file};
use ferrobase_js::CronSpec;
use ferrobase_s3::{S3Config, S3Secret};
use serde_json::{Value, json};

use crate::backup_settings::{BACKUP_KEY_ENV, BackupSettings, BackupTargetChoice, S3_SECRET_KEY, backup_key};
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
    schema_version: String,
    /// One set (and its prune) at a time. It is tried, never waited for.
    run: tokio::sync::Mutex<()>,
    /// Set at the stop of the server: the copy of the database ends within one step.
    cancel: Arc<AtomicBool>,
    /// The count of the runs that ended, `ok` or failed.
    runs: tokio::sync::watch::Sender<u64>,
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
    /// A start that must stop: a local directory that cannot be used, an S3 target with no valid backup key or no secret,
    /// or a bucket that refuses the probe. Each message names the key or the env name, never a value.
    pub fn open(
        settings: &BackupSettings,
        data: &Path,
        database: Arc<Database>,
        files: Arc<Files>,
        auth: &Arc<Auth>,
        env: &EnvValues,
        schema_version: String,
    ) -> anyhow::Result<Arc<BackupService>> {
        let secret: Arc<dyn S3Secret> = AuthS3Secret::of(auth, S3_SECRET_KEY);
        BackupService::open_with_secret(settings, data, database, files, secret, env, schema_version)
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
        schema_version: String,
    ) -> anyhow::Result<Arc<BackupService>> {
        let (held, key) = match &settings.target {
            BackupTargetChoice::Local { dir } => {
                // `Settings::default` (the test binary) has no data directory to resolve against: an empty `dir` is the
                // default one. `serve` always gives a resolved `dir`.
                let dir = if dir.as_os_str().is_empty() { BackupSettings::default_dir(data) } else { dir.clone() };
                // One check that the directory opens; the lock is let go at once.
                LocalTarget::open(&dir).map_err(|error| anyhow!("backup.dir cannot be used: {error}"))?;
                (Held::Local(dir), settings.start_key(env)?.map(Arc::new))
            }
            BackupTargetChoice::S3(config) => {
                let Some(key) = backup_key(env)?.map(Arc::new) else {
                    bail!("set {BACKUP_KEY_ENV} (base64url of 32 bytes; `ferrobase backup new-key` makes one) for backup.target = s3");
                };
                let target = open_s3(config, secret, &database, &key, data)?;
                (Held::S3(Arc::new(target)), Some(key))
            }
        };
        Ok(Arc::new(BackupService {
            held,
            keep: settings.keep,
            schedule: settings.cron(),
            data: data.to_path_buf(),
            database,
            files,
            key,
            parts: backup_parts(),
            schema_version,
            run: tokio::sync::Mutex::new(()),
            cancel: Arc::new(AtomicBool::new(false)),
            runs: tokio::sync::watch::channel(0).0,
        }))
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
    /// `backup_running` when a set runs; `backup_failed` (with the fixed text of the error) when the set or the prune fails.
    pub async fn run_now(&self, kind: Kind) -> Result<Value, AuthError> {
        let Ok(_running) = self.run.try_lock() else { return Err(running()) };
        self.cancel.store(false, Ordering::SeqCst);
        let done = self.run_locked(kind).await;
        self.runs.send_modify(|count| *count += 1);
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
    }

    /// The sealed sets of the target: `{sets: [{id, kind, at, bytes, blobs}]}`, in id order.
    ///
    /// # Errors
    /// `backup_running` when a set runs; `backup_failed` when the target cannot be read or belongs to another database.
    pub async fn list(&self) -> Result<Value, AuthError> {
        let Ok(_running) = self.run.try_lock() else { return Err(running()) };
        self.list_locked().await.map_err(|error| failed(&error))
    }

    async fn open_target(&self) -> Result<Opened, BackupError> {
        match &self.held {
            Held::S3(target) => Ok(Opened::S3(target.clone())),
            Held::Local(dir) => {
                let dir = dir.clone();
                let opening = tokio::task::spawn_blocking(move || LocalTarget::open(&dir));
                Ok(Opened::Local(opening.await.map_err(|_| BackupError::Internal)??))
            }
        }
    }

    /// The database id (the one that the target must belong to) and the connection of the copy.
    async fn source_connection(&self) -> Result<(rusqlite::Connection, String), BackupError> {
        let (database, file) = (self.database.clone(), database_file(&self.data.join("db")));
        tokio::task::spawn_blocking(move || {
            let id = database.database_id().map_err(|_| BackupError::Sqlite(rusqlite::ffi::SQLITE_ERROR))?;
            Ok((open_source(&file)?, format!("{id:016x}")))
        })
        .await
        .map_err(|_| BackupError::Internal)?
    }

    async fn run_locked(&self, kind: Kind) -> Result<Value, BackupError> {
        let opened = self.open_target().await?;
        let target = opened.target();
        let (connection, database_id) = self.source_connection().await?;
        let source = SetSource {
            database: connection,
            files: Some(&self.files),
            parts: &self.parts,
            kind,
            at_ms: self.database.now_ms(),
            binary: env!("CARGO_PKG_VERSION"),
            schema_version: Some(&self.schema_version),
            key_check: target.key_check(),
        };
        let report = write_set(target, source, &self.cancel).await?;
        let pruned = prune(target, self.keep, Some(&report.set), self.key.as_deref(), &database_id).await?;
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
        let (_, database_id) = self.source_connection().await?;
        // A read of a target that another database owns shows nothing of it.
        if target.get_owner().await?.is_some_and(|owner| owner != database_id) {
            return Err(BackupError::OtherOwner);
        }
        let mut sets = Vec::new();
        for (id, sealed) in target.sets().await? {
            if !sealed {
                continue;
            }
            match read_sealed_manifest(target, &id, self.key.as_deref()).await {
                Ok(manifest) => {
                    let bytes: u64 = manifest.parts.iter().map(|part| part.bytes).sum();
                    let blobs = manifest.parts.iter().find(|part| part.name == "blobs.txt").and_then(|part| part.count).unwrap_or(0);
                    sets.push(
                        json!({"id": id.as_str(), "kind": manifest.kind.as_str(), "at": manifest.at, "bytes": bytes, "blobs": blobs}),
                    );
                }
                // A set that does not check is left out of the list, and the line says why (a code, never a name).
                Err(error) => {
                    tracing::warn!(event = "backup_list_skipped", code = error.code(), "backup_list_skipped: a set does not check");
                }
            }
        }
        Ok(json!({"sets": sets}))
    }
}

/// The S3 target, checked (the secret, the probe of 1e-5). The probe runs on a target of its own: the client of a probe
/// lives on a short runtime, and the service gets a client for the main runtime.
fn open_s3(
    config: &S3Config,
    secret: Arc<dyn S3Secret>,
    database: &Arc<Database>,
    key: &Arc<BackupKey>,
    data: &Path,
) -> anyhow::Result<S3Target> {
    if !matches!(secret.secret(), Ok(Some(_))) {
        bail!(
            "set the secret {S3_SECRET_KEY} (`ferrobase config secret set {S3_SECRET_KEY}`, or the env name {}) for backup.target = s3",
            Registry::env_name(S3_SECRET_KEY)
        );
    }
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

/// One HEAD of the bucket on a runtime of its own: a refusal stops the start, an outage does not.
fn probe(target: &S3Target, config: &S3Config) -> anyhow::Result<()> {
    let probed = std::thread::scope(|scope| {
        scope
            .spawn(|| {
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
        BackupError::S3 { code: "status", status: Some(300..=399 | 400..=407 | 409..=428 | 430..=499) } => bail!(
            "backup_target_refused: the S3 service refused the bucket {bucket} at {endpoint}; check backup.s3.accessKeyId, backup.s3.secretAccessKey, backup.s3.bucket and backup.s3.endpoint"
        ),
        BackupError::S3 { code: "bad_answer" | "no_credentials", .. } => bail!(
            "backup_target_refused: the bucket {bucket} at {endpoint} gave no answer that the backup can use; check backup.s3.endpoint and backup.s3.secretAccessKey"
        ),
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

/// The task of the schedule. `end` sets the cancel flag, aborts the task and waits for it; a set that was cut has no seal,
/// so no list shows it and the next prune deletes it.
pub struct BackupGuard {
    handle: Option<tokio::task::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
}

impl BackupGuard {
    /// Ends the task: the copy of the database stops within one step, and the task is aborted and joined.
    pub async fn end(mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.abort();
            // An aborted task gives a cancelled join; a task that panicked is already logged by its panic hook.
            let _ = handle.await;
        }
    }
}

impl Drop for BackupGuard {
    fn drop(&mut self) {
        if let Some(handle) = &self.handle {
            self.cancel.store(true, Ordering::SeqCst);
            handle.abort();
        }
    }
}

/// Starts the schedule task, which waits on `clock` for each time of `backup.schedule` (UTC). It has no task when the
/// service has no schedule. A time that passed while the server was stopped is not made up. The next time is computed
/// after each set, so a set that runs longer than the interval skips the times inside it.
pub fn start_schedule(service: &Arc<BackupService>, clock: Arc<dyn Clock>) -> BackupGuard {
    let cancel = service.cancel.clone();
    if service.schedule.is_none() {
        return BackupGuard { handle: None, cancel };
    }
    let service = service.clone();
    let handle = tokio::spawn(async move {
        while let Some(at) = service.schedule.as_ref().and_then(|spec| spec.next_after(clock.now_ms())) {
            clock.sleep_until(at).await;
            if let Err(error) = service.run_now(Kind::Scheduled).await
                && error.code == "backup_running"
            {
                tracing::warn!(event = "backup_skipped", "backup_skipped: a backup runs; this time is skipped");
            }
        }
    });
    BackupGuard { handle: Some(handle), cancel }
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
