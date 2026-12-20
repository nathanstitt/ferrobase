//! `ferrobase files migrate-store` (plan 1e-5, ruling 17): copies each blob of the files to the other store, checks each
//! copy, and only then records the new store. It runs only with no server: it takes the lock of the data directory and
//! holds it for the whole run. It never deletes a blob of either store, so the old store stays whole. No message of this
//! module holds a secret, a key id, a URL or the text of an S3 answer.
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::anyhow;
use ferrobase_auth::Auth;
use ferrobase_auth::control::{self, Reach};
use ferrobase_data::Database;
use ferrobase_data::files::{BlobStore, CopyError, CopyReport, Files, FilesAnswer, FilesOp, StoreIdentity, copy_blobs};
use ferrobase_s3::S3Blobs;
use serde_json::{Value, json};

use crate::auth_command::{DirectInputs, failure, open_direct, secure_data, unreachable_answer};
use crate::file_settings::{FileSettings, S3Keys, StoreChoice, s3_keys};
use crate::files_http::MasterFileKey;
use crate::migrate::Outcome;
use crate::store_service::{AuthS3Secret, SECRET_KEY};
use crate::{AuthStart, serve_settings};

/// The store that the blobs go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum StoreTarget {
    /// The local disk, `<data>/files`.
    Local,
    /// The S3 bucket of the `files.s3.*` keys.
    S3,
}

/// The flags of the command (ruling 17).
#[derive(Debug, Clone)]
pub struct MigrateArgs {
    /// `--to`: the store that gets the blobs.
    pub to: StoreTarget,
    /// `--data`: the data directory, which no server holds.
    pub data: PathBuf,
    /// `--config`: the configuration file of the settings.
    pub config: Option<PathBuf>,
    /// `--env-file`: the `.env` file of the settings.
    pub env_file: Option<PathBuf>,
    /// `--public-url`: the public URL of the server (the settings of auth need it).
    pub public_url: Option<String>,
    /// `--app`: the app directory, whose `package.json` gives settings.
    pub app: Option<PathBuf>,
    /// `--json`: one JSON document on stdout, also for an error.
    pub json: bool,
}

/// What a finished run did.
struct Done {
    copied: u64,
    present: u64,
    store: StoreIdentity,
    /// The target was the recorded store already.
    nothing_to_do: bool,
}

/// `ferrobase files migrate-store`.
///
/// # Errors
/// A failure to read the arguments; each other failure is an `Outcome` with exit 1.
pub async fn migrate_store(args: MigrateArgs) -> anyhow::Result<Outcome> {
    let result = run(&args).await;
    Ok(outcome(&args, &result))
}

fn outcome(args: &MigrateArgs, result: &Result<Done, Value>) -> Outcome {
    match result {
        Ok(done) if args.json => {
            let document = json!({"copied": done.copied, "present": done.present, "store": done.store.as_str()});
            Outcome { code: 0, stdout: format!("{document}\n"), stderr: String::new() }
        }
        Ok(done) => Outcome { code: 0, stdout: success_text(args, done), stderr: String::new() },
        Err(answer) if args.json => Outcome { code: 1, stdout: format!("{answer}\n"), stderr: String::new() },
        Err(answer) => {
            let code = answer["error"]["code"].as_str().unwrap_or("storage");
            let message = answer["error"]["message"].as_str().unwrap_or("");
            Outcome { code: 1, stdout: String::new(), stderr: format!("error: {code}: {message}\n") }
        }
    }
}

fn success_text(args: &MigrateArgs, done: &Done) -> String {
    if done.nothing_to_do {
        return format!("nothing to do: the blobs are in {}\n", done.store.as_str());
    }
    let key = if args.to == StoreTarget::S3 { "s3" } else { "local" };
    format!(
        "copied {}, present {}; the blobs are now in {}\nset files.store = {key} before the next start\n",
        done.copied,
        done.present,
        done.store.as_str()
    )
}

/// The lock, then the work. The lock goes last: the service and the database are closed when `locked` returns.
async fn run(args: &MigrateArgs) -> Result<Done, Value> {
    secure_data(&args.data)?;
    let lock = match control::reach(&args.data) {
        Ok(Reach::Direct(lock)) => lock,
        Ok(Reach::Socket(_)) => {
            return Err(failure("server_running", "a server runs on this data directory: stop it, then run the command again"));
        }
        Ok(Reach::Unreachable { cause }) => return Err(unreachable_answer(cause.as_ref())),
        Err(error) => return Err(failure(error.code, &error.message)),
    };
    let result = locked(args).await;
    drop(lock);
    result
}

fn internal(error: &anyhow::Error) -> Value {
    failure("storage", &format!("{error:#}"))
}

/// The settings, the auth service of the direct path (the secret), the stores and the copy.
async fn locked(args: &MigrateArgs) -> Result<Done, Value> {
    let registry = serve_settings::registry().map_err(|error| failure("storage", &error.message))?;
    let start = AuthStart {
        flags: args.public_url.iter().map(|url| ("http.publicUrl".to_string(), url.clone())).collect(),
        set: Vec::new(),
        env_file: args.env_file.clone(),
        config: args.config.clone(),
        no_config: false,
    };
    let layers = serve_settings::layers(&args.data, args.app.as_deref(), None, &start).map_err(|error| internal(&error))?;
    serve_settings::check(&layers, &registry).map_err(|error| internal(&error))?;
    let settings = FileSettings::resolve(&layers, &registry).map_err(|error| internal(&error))?;
    let direct = DirectInputs::new(&args.app, &args.public_url, &args.env_file, &args.config, registry.clone());
    let auth = open_direct(&args.data, &direct).await.map_err(|error| internal(&error))??;
    let database = auth.database().clone();
    let recorded = recorded_identity(&database).await?;

    // The S3 keys of the target, or of the source that holds the blobs; never both (a copy between two buckets goes
    // through the local store, in two runs).
    let configured = match &settings.store {
        StoreChoice::S3(keys) => Some((**keys).clone()),
        StoreChoice::Local => None,
    };
    let target = match args.to {
        StoreTarget::Local => StoreIdentity::local(),
        StoreTarget::S3 => match &configured {
            Some(keys) => keys.config.identity(),
            None => return Err(failure("invalid_request", "set files.store = s3 and the files.s3 keys first")),
        },
    };
    if target == recorded {
        return Ok(Done { copied: 0, present: 0, store: target, nothing_to_do: true });
    }
    // The source is read with the keys as they are, also when `files.store` is local: they name the store that holds the
    // blobs.
    let source_keys = if recorded.is_local() {
        None
    } else {
        let keys = match configured.clone() {
            Some(keys) => keys,
            None => s3_keys(&layers, &registry, "to read the S3 store that holds the blobs").map_err(|error| internal(&error))?,
        };
        if keys.config.identity() != recorded {
            return Err(failure(
                "store_mismatch",
                &format!("the blobs are in the store {}; the files.s3 keys name {}", recorded.as_str(), keys.config.identity().as_str()),
            ));
        }
        Some(keys)
    };
    let s3_keys = if args.to == StoreTarget::S3 { configured } else { source_keys };
    let s3 = match s3_keys {
        Some(keys) => Some(open_s3(&keys, &auth, &database).await?),
        None => None,
    };

    let files = open_files(args, &auth, &database, &settings)?;
    let local: Arc<dyn BlobStore> = Arc::new(files.temp_area().clone());
    let (from, to): (Arc<dyn BlobStore>, Arc<dyn BlobStore>) = match (args.to, s3) {
        (StoreTarget::S3, Some(s3)) => (local, s3),
        (StoreTarget::Local, Some(s3)) => (s3, local),
        // `to` is the recorded store, or the keys were missing: both were answered above.
        (_, None) => return Err(failure("storage", "the stores of the copy could not be chosen")),
    };
    let copied = copy_blobs(&files, from.as_ref(), to.as_ref()).await;
    drop((from, to));
    drop(files);
    drop(auth);
    match copied {
        Ok(CopyReport { copied, present }) => Ok(Done { copied, present, store: target, nothing_to_do: false }),
        Err(error) => Err(copy_failure(&error, &recorded)),
    }
}

/// The store that `_file_store` names; none is `local`. A text that is not an identity stops the command.
async fn recorded_identity(database: &Arc<Database>) -> Result<StoreIdentity, Value> {
    let database = database.clone();
    let answer = ferrobase_log::spawn_blocking(move || database.files(FilesOp::StoreGet))
        .await
        .map_err(|_| failure("storage", "the store of files was not read"))?
        .map_err(|error| failure("storage", &format!("the store of files was not read: {}", error.message)))?;
    let FilesAnswer::Store(text) = answer else {
        return Err(failure("storage", "the store of files was not read: the answer is not a store"));
    };
    match text {
        None => Ok(StoreIdentity::local()),
        Some(text) => StoreIdentity::parse(&text).ok_or_else(|| {
            failure(
                "storage",
                "the table _file_store holds a text that is not a store identity; the blobs cannot be placed: repair it first",
            )
        }),
    }
}

/// The S3 store of `keys` with the secret of the auth service, checked with one request. A missing secret, a refused key
/// and an unreachable bucket stop the command before a blob moves.
async fn open_s3(keys: &S3Keys, auth: &Arc<Auth>, database: &Arc<Database>) -> Result<Arc<dyn BlobStore>, Value> {
    let secret =
        auth.secrets().get(auth, SECRET_KEY).map_err(|_| failure("storage", &format!("the secret {SECRET_KEY} cannot be read")))?;
    if secret.is_none() {
        return Err(failure("invalid_request", &format!("{SECRET_KEY} is not set: set it with ferrobase config secret set {SECRET_KEY}")));
    }
    drop(secret);
    let store = S3Blobs::new(keys.config.clone(), AuthS3Secret::of(auth, SECRET_KEY), database.clock())
        .map_err(|error| failure("storage", &format!("the S3 store cannot be made: {error}")))?;
    // The text of an `S3Error` is fixed: no URL, query or answer.
    store.probe().await.map_err(|error| {
        failure(
            "store_refused",
            &format!("the S3 store did not accept a check of the bucket ({error}); check the files.s3 keys and the secret"),
        )
    })?;
    Ok(Arc::new(store))
}

/// The files service of the database at `<data>/files`: its temp area is the place of each copy before it goes to the
/// target.
fn open_files(args: &MigrateArgs, auth: &Arc<Auth>, database: &Arc<Database>, settings: &FileSettings) -> Result<Files, Value> {
    let root = args.data.join("files");
    let key = Arc::new(MasterFileKey::of(auth));
    Files::open(&root, database.clone(), key, settings.limits(), auth.settings().public_origin())
        .map_err(|error| internal(&anyhow!("cannot open the files service in {}: {}", root.display(), error.kind())))
}

fn copy_failure(error: &CopyError, recorded: &StoreIdentity) -> Value {
    let code = match error {
        CopyError::Missing { .. } => "blob_missing",
        CopyError::Corrupt { .. } | CopyError::TargetCorrupt { .. } => "blob_corrupt",
        CopyError::Store { .. } => "store_failed",
        CopyError::Database(_) => "storage",
    };
    failure(code, &format!("{error}; the store is still {}; run the command again", recorded.as_str()))
}
