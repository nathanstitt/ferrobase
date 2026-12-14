//! The store of the blobs of files at the start of `serve` (plan 1e-5, Task 8): the choice of the local or the S3 store,
//! the check of the store against `_file_store` (ruling 4) and the probe of the bucket (ruling 13). No message of this
//! module holds the access key id, the secret key, a URL or the text of a `reqwest` error.
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use ferrobase_auth::Auth;
use ferrobase_data::files::{BlobStore, Files, FilesAnswer, FilesOp, LocalBlobs, StoreIdentity};
use ferrobase_data::{Clock, Database};
use ferrobase_s3::{S3Blobs, S3Error, S3Secret};
use zeroize::Zeroizing;

use crate::file_settings::{S3Keys, StoreChoice};

/// The secret key of the S3 store.
pub const SECRET_KEY: &str = "files.s3.secretAccessKey";

/// The secret of the S3 store from the secrets of the auth service (ruling 11). The service is held weakly, so the
/// store, which the files service holds, never keeps it alive.
pub struct AuthS3Secret {
    auth: Weak<Auth>,
    key: &'static str,
}

impl AuthS3Secret {
    /// The secret `key` of `auth`: `SECRET_KEY` for the files store, `backup.s3.secretAccessKey` for the backups.
    #[must_use]
    pub fn of(auth: &Arc<Auth>, key: &'static str) -> Arc<AuthS3Secret> {
        Arc::new(AuthS3Secret { auth: Arc::downgrade(auth), key })
    }
}

impl std::fmt::Debug for AuthS3Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthS3Secret").finish_non_exhaustive()
    }
}

impl S3Secret for AuthS3Secret {
    fn generation(&self) -> u64 {
        self.auth.upgrade().map_or(0, |auth| *auth.secrets().changes().borrow())
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        let Some(auth) = self.auth.upgrade() else { return Ok(None) };
        // The text of the error is not kept: it is no part of a message.
        match auth.secrets().get(&auth, self.key) {
            Ok(found) => Ok(found.map(|(secret, _)| secret)),
            Err(_) => Err(S3Error::NoCredentials),
        }
    }
}

/// What the start found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreStart {
    /// The store is ready: the start sweep may run.
    Ready,
    /// The probe of the bucket did not get an answer: the start goes on and skips the start sweep.
    Unreachable,
}

/// Opens the store of `choice` and checks it against `_file_store` (rulings 4 and 13). Synchronous: the caller holds
/// the data-directory lock; the requests run on a current-thread runtime of a scoped thread (the model of the start
/// sweep, fact F22).
///
/// # Errors
/// A start that must stop (each message names the keys, never a secret).
pub fn open_store(
    choice: &StoreChoice,
    database: &Arc<Database>,
    auth: &Arc<Auth>,
    public_origin: &str,
    root: &Path,
) -> anyhow::Result<(Arc<dyn BlobStore>, StoreStart)> {
    let recorded = recorded_identity(database)?;
    match choice {
        StoreChoice::Local => {
            if !recorded.is_local() {
                bail!(
                    "the blobs are in the store {}; files.store is local: run `ferrobase files migrate-store --to local` with the S3 keys of that store, or set files.store back",
                    recorded.as_str()
                );
            }
            let local = LocalBlobs::at(root).context("cannot open the local store of files")?;
            Ok((Arc::new(local), StoreStart::Ready))
        }
        StoreChoice::S3(keys) => open_s3(keys, &recorded, database, auth, public_origin),
    }
}

/// The store that `_file_store` names; none is `local`. A text that is not an identity stops the start.
fn recorded_identity(database: &Arc<Database>) -> anyhow::Result<StoreIdentity> {
    let answer = database.files(FilesOp::StoreGet).map_err(|error| anyhow!("the store of files was not read: {}", error.message))?;
    let FilesAnswer::Store(text) = answer else { bail!("the store of files was not read: the answer is not a store") };
    match text {
        None => Ok(StoreIdentity::local()),
        Some(text) => StoreIdentity::parse(&text)
            .ok_or_else(|| anyhow!("the table _file_store holds a text that is not a store identity; the blobs cannot be placed: do not start until it is repaired")),
    }
}

fn open_s3(
    keys: &S3Keys,
    recorded: &StoreIdentity,
    database: &Arc<Database>,
    auth: &Arc<Auth>,
    public_origin: &str,
) -> anyhow::Result<(Arc<dyn BlobStore>, StoreStart)> {
    let config = &keys.config;
    // A wrong credential must not look like a running server (ruling 13): a missing secret stops the start.
    let secret = auth.secrets().get(auth, SECRET_KEY).map_err(|_| anyhow!("the secret {SECRET_KEY} cannot be read"))?;
    if secret.is_none() {
        bail!("files.store is s3 and {SECRET_KEY} is not set: set it with ferrobase config secret set {SECRET_KEY}");
    }
    drop(secret);
    // The S3 answer cannot carry the sandbox policy, so a redirect to the origin of the app would run a file with the
    // rights of the app (ruling 12).
    if keys.redirect && config.bucket_origin() == public_origin {
        bail!(
            "files.s3.redirect needs a bucket origin that is not the origin of the app: the files would run with the rights of the app; set files.s3.redirect = false or use another endpoint"
        );
    }
    let configured = config.identity();
    let adopt = decide(recorded, &configured, database)?;
    // The probe has a client of its own: its connections die with its short runtime, and the service never sees them.
    let start = probe(&new_s3(keys, database, auth)?, config.bucket(), config.endpoint().as_str().trim_end_matches('/'))?;
    let store = new_s3(keys, database, auth)?;
    // After the probe: a refused store must leave no record, or a start with files.store local would then stop.
    if adopt {
        database
            .files(FilesOp::StoreSet { identity: configured.as_str().to_string() })
            .map_err(|error| anyhow!("the store of files was not recorded: {}", error.message))?;
        tracing::info!(
            event = "files_store_adopted",
            store = configured.as_str(),
            "files_store_adopted: a new deployment keeps its blobs in the S3 store"
        );
    }
    Ok((Arc::new(store), start))
}

/// Whether the deployment adopts the configured S3 store (a new deployment), or goes on with the recorded one.
fn decide(recorded: &StoreIdentity, configured: &StoreIdentity, database: &Arc<Database>) -> anyhow::Result<bool> {
    if recorded == configured {
        return Ok(false);
    }
    if recorded.is_local() {
        let answer =
            database.files(FilesOp::HasBlobs).map_err(|error| anyhow!("the blobs of files were not counted: {}", error.message))?;
        let FilesAnswer::InUse(has_blobs) = answer else { bail!("the blobs of files were not counted: the answer is not a count") };
        if !has_blobs {
            return Ok(true);
        }
        bail!(
            "the blobs are in the store local; files.store is s3 ({}): run `ferrobase files migrate-store --to s3` to copy them, or set files.store back",
            configured.as_str()
        );
    }
    bail!(
        "the blobs are in the store {}; files.store is s3 ({}): run `ferrobase files migrate-store --to local` with the S3 keys of the first store, and then `--to s3`, or set files.store back",
        recorded.as_str(),
        configured.as_str()
    );
}

/// The most time that the start sweep of an S3 store runs (a stalled bucket after the probe must not hold the start).
pub const START_SWEEP_LIMIT: Duration = Duration::from_secs(30);

/// Sweeps the blobs of the trash at the start, under the lock of the data directory, on a runtime of a scoped thread.
/// The sweep stops at the first delete that ends in a time-out or a connect error (`Files::sweep`). With a `limit` the
/// sweep is also cut at the limit of `clock`: a cut is safe (the mark clears on drop and the trash rows stay for the
/// hourly trim).
///
/// # Errors
/// The sweep failed.
pub fn sweep_at_start(files: &Files, clock: &dyn Clock, limit: Option<Duration>) -> anyhow::Result<()> {
    // The sweep is async (it waits on blocking tasks); the start is not, and can run on a runtime thread or off one. A
    // runtime of its own on a scoped thread works in both.
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().context("cannot start the sweep of files")?;
                let swept = match limit {
                    Some(limit) => runtime.block_on(crate::routes_http::before(clock, limit, files.sweep())),
                    None => Some(runtime.block_on(files.sweep())),
                };
                match swept {
                    Some(result) => result.map(|_| ()).map_err(|error| anyhow!("the blobs of files were not swept: {}", error.message)),
                    None => {
                        tracing::warn!(
                            event = "files_start_sweep_cut",
                            "files_start_sweep_cut: the store did not answer in time; the trash stays for the hourly trim"
                        );
                        Ok(())
                    }
                }
            })
            .join()
            .map_err(|_| anyhow!("the sweep of files panicked"))?
    })
}

/// A store of the same choice with a client of its own, for the start (the probe and the start sweep). The client of the
/// start lives on the short runtimes of the start; the service gets another client for the main runtime.
///
/// # Errors
/// The store cannot be made.
pub fn start_store(choice: &StoreChoice, database: &Arc<Database>, auth: &Arc<Auth>, root: &Path) -> anyhow::Result<Arc<dyn BlobStore>> {
    match choice {
        StoreChoice::Local => Ok(Arc::new(LocalBlobs::at(root).context("cannot open the local store of files")?)),
        StoreChoice::S3(keys) => Ok(Arc::new(new_s3(keys, database, auth)?)),
    }
}

fn new_s3(keys: &S3Keys, database: &Arc<Database>, auth: &Arc<Auth>) -> anyhow::Result<S3Blobs> {
    S3Blobs::new(keys.config.clone(), AuthS3Secret::of(auth, SECRET_KEY), database.clock())
        .map_err(|error| anyhow!("the S3 store cannot be made: {error}"))
}

/// One HEAD of the bucket on a runtime of its own (ruling 13): a refusal stops the start, an outage does not.
fn probe(store: &S3Blobs, bucket: &str, endpoint: &str) -> anyhow::Result<StoreStart> {
    let probed = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| anyhow!("cannot start the probe of the S3 store"))?;
                Ok::<_, anyhow::Error>(runtime.block_on(store.probe()))
            })
            .join()
            .map_err(|_| anyhow!("the probe of the S3 store panicked"))?
    })?;
    let Err(error) = probed else { return Ok(StoreStart::Ready) };
    match error {
        // A 3xx (the client follows none), a 4xx but a time-out or a rate limit, is a wrong configuration, not an outage.
        S3Error::Status(status @ (300..=399 | 400..=407 | 409..=428 | 430..=499)) => bail!(
            "files_store_refused: the S3 service answered {status} for the bucket {bucket} at {endpoint}; check files.s3.accessKeyId, files.s3.secretAccessKey, files.s3.bucket and files.s3.endpoint"
        ),
        S3Error::BadAnswer => bail!(
            "files_store_refused: the S3 service at {endpoint} gave an answer that the store cannot use for the bucket {bucket}; check files.s3.endpoint"
        ),
        S3Error::NoCredentials => bail!(
            "files_store_refused: the bucket {bucket} at {endpoint} was not asked; check files.s3.secretAccessKey, which is not a valid secret key"
        ),
        _ => {
            // The text of an `S3Error` is fixed: no URL, query or answer.
            tracing::warn!(
                event = "files_store_unreachable",
                reason = %error,
                bucket,
                endpoint,
                "files_store_unreachable: the S3 store did not answer; the server starts and the start sweep of blobs is skipped"
            );
            Ok(StoreStart::Unreachable)
        }
    }
}
