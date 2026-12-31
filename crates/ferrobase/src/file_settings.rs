//! The settings of files (spec 6.1, plan ruling 23): the keys `files.*`, each a deployment value with no flag. `files.s3.secretAccessKey` is a secret key: it is never read
//! here, never in the configuration file and never in a message. A refusal names the key, its source and the rule; it
//! never holds a value.
use std::time::Duration;

use anyhow::Context as _;
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry, Source};
use ferrobase_data::files::FileLimits;
use ferrobase_s3::{S3Config, S3ConfigError};

use crate::serve_settings::{boolean, scalar, whole};
use crate::stored_settings::{CheckReason, key_fault};

/// The largest `files.maxUploadMb`: 100 GiB.
const MAX_UPLOAD_MB: u64 = 102_400;
/// The largest `files.urlMinutes`: 7 days.
const MAX_URL_MINUTES: u64 = 10_080;
/// The largest `files.unattachedHours`: 365 days.
const MAX_UNATTACHED_HOURS: u64 = 8_760;
/// The largest `files.uploads`.
const MAX_UPLOADS: u64 = 4_096;

/// A key of files: of the org, as the files of each org are in its own data directory or bucket.
const fn file_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Org }
}

/// The S3 keys that are not secret (ruling 20). `Debug` holds no access key id (see `S3Config`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Keys {
    /// The checked deployment keys.
    pub config: ferrobase_s3::S3Config,
    /// `files.s3.redirect`: a download is a 302 to a presigned URL.
    pub redirect: bool,
}

/// The store of the blobs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StoreChoice {
    /// The local disk.
    #[default]
    Local,
    /// An S3 bucket.
    S3(Box<S3Keys>),
}

/// The settings of files (spec 6.1, ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSettings {
    /// `files.store`: the store of the blobs.
    pub store: StoreChoice,
    /// A `files.s3.*` key is set while the store is local.
    pub s3_keys_unused: bool,
    /// `files.maxUploadMb`: the largest upload, 100.
    pub max_upload_mb: u64,
    /// `files.urlMinutes`: the life of a signed URL, 60.
    pub url_minutes: u64,
    /// `files.unattachedHours`: how long an unattached file stays, 24.
    pub unattached_hours: u64,
    /// `files.uploads`: the uploads at one time in all, 64.
    pub uploads: usize,
    /// `files.uploadsPerUser`: the uploads at one time for one user, 8.
    pub uploads_per_user: usize,
}

impl Default for FileSettings {
    fn default() -> Self {
        FileSettings {
            store: StoreChoice::Local,
            s3_keys_unused: false,
            max_upload_mb: 100,
            url_minutes: 60,
            unattached_hours: 24,
            uploads: 64,
            uploads_per_user: 8,
        }
    }
}

impl FileSettings {
    /// The five keys of 1e-2 and the nine of 1e-5 (eight deployment values and the secret `files.s3.secretAccessKey`).
    pub const KEYS: &'static [KeySpec] = &[
        file_key("files.maxUploadMb"),
        file_key("files.urlMinutes"),
        file_key("files.unattachedHours"),
        file_key("files.uploads"),
        file_key("files.uploadsPerUser"),
        file_key("files.store"),
        file_key("files.s3.endpoint"),
        file_key("files.s3.region"),
        file_key("files.s3.bucket"),
        file_key("files.s3.prefix"),
        file_key("files.s3.pathStyle"),
        file_key("files.s3.accessKeyId"),
        file_key("files.s3.redirect"),
        KeySpec { key: "files.s3.secretAccessKey", place: Place::Secret, repeat: false, level: Level::Org },
    ];

    /// The settings from the layers: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that is not a whole number in its range; the message names the key, the source and the range, and holds
    /// no other value.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<FileSettings> {
        let defaults = FileSettings::default();
        let number = |key: &str, max: u64, default: u64| -> anyhow::Result<u64> {
            Ok(whole(layers, registry, key, 1, max)?.map_or(default, |(value, _)| value))
        };
        let size = |value: u64, key: &str| -> anyhow::Result<usize> {
            usize::try_from(value).with_context(|| format!("the setting {key} does not fit this machine"))
        };
        let uploads = number("files.uploads", MAX_UPLOADS, size_u64(defaults.uploads))?;
        let (store, s3_keys_unused) = resolve_store(layers, registry)?;
        Ok(FileSettings {
            store,
            s3_keys_unused,
            max_upload_mb: number("files.maxUploadMb", MAX_UPLOAD_MB, defaults.max_upload_mb)?,
            url_minutes: number("files.urlMinutes", MAX_URL_MINUTES, defaults.url_minutes)?,
            unattached_hours: number("files.unattachedHours", MAX_UNATTACHED_HOURS, defaults.unattached_hours)?,
            uploads: size(uploads, "files.uploads")?,
            uploads_per_user: size(
                number("files.uploadsPerUser", uploads, size_u64(defaults.uploads_per_user).min(uploads))?,
                "files.uploadsPerUser",
            )?,
        })
    }

    /// The limits of the files service.
    #[must_use]
    pub fn limits(&self) -> FileLimits {
        FileLimits {
            max_upload_bytes: self.max_upload_mb.saturating_mul(1024 * 1024),
            url_life: Duration::from_secs(self.url_minutes.saturating_mul(60)),
            unattached: Duration::from_secs(self.unattached_hours.saturating_mul(3600)),
        }
    }
}

/// The `files.s3.*` keys that are not secret.
const S3_PLAIN_KEYS: [&str; 7] = [
    "files.s3.endpoint",
    "files.s3.region",
    "files.s3.bucket",
    "files.s3.prefix",
    "files.s3.pathStyle",
    "files.s3.accessKeyId",
    "files.s3.redirect",
];

/// A refusal with the key, the source and the rule, and no value.
pub(crate) fn refusal(key: &str, source: &Source, rule: &str) -> anyhow::Error {
    key_fault(key, CheckReason::NotValid, format!("the setting {key} ({}): {rule}", source.describe(key)))
}

/// The store, and whether a `files.s3.*` key is set while the store is local. The secret key is never read here.
fn resolve_store(layers: &Layers, registry: &Registry) -> anyhow::Result<(StoreChoice, bool)> {
    let store = scalar(layers, registry, "files.store")?;
    let source = match store {
        None => return Ok((StoreChoice::Local, any_s3_key(layers, registry))),
        Some((text, _)) if text == "local" => return Ok((StoreChoice::Local, any_s3_key(layers, registry))),
        Some((text, source)) if text == "s3" => source,
        Some((_, source)) => return Err(refusal("files.store", &source, "must be local or s3")),
    };
    let why = format!("when files.store is s3 ({})", source.describe("files.store"));
    let keys = resolve_s3(layers, registry, &why)?;
    Ok((StoreChoice::S3(Box::new(keys)), false))
}

/// The S3 keys, whatever `files.store` is: `ferrobase files migrate-store` reads them while the store is local (the
/// blobs are in the store that they name, or go to it). `purpose` says why they are needed, in the words of a message.
///
/// # Errors
/// A key that is missing or that its rule refuses; the message names the key, its source and the rule, never a value.
pub fn s3_keys(layers: &Layers, registry: &Registry, purpose: &str) -> anyhow::Result<S3Keys> {
    resolve_s3(layers, registry, purpose)
}

/// The keys `files.s3.*` that are not secret.
fn resolve_s3(layers: &Layers, registry: &Registry, why: &str) -> anyhow::Result<S3Keys> {
    let config = s3_keys_of(layers, registry, "files.s3", why)?;
    let redirect = boolean(layers, registry, "files.s3.redirect")?.is_none_or(|(value, _)| value);
    Ok(S3Keys { config, redirect })
}

/// The S3 keys of a section (`files.s3` or `backup.s3`): the rules of 1e-5 with the key names of that section. `why` says
/// why the keys are needed, in the words of a message ("when backup.target is s3 (…)").
///
/// # Errors
/// A key that is missing or that the rules of `S3Config` refuse; the message names the key of the section, its source and
/// the rule, never a value.
pub fn s3_keys_of(layers: &Layers, registry: &Registry, section: &str, why: &str) -> anyhow::Result<S3Config> {
    // The source named when a rule has no key of its own.
    let source = &Source::Default;
    let name = |part: &str| format!("{section}.{part}");
    let text = |key: &str| scalar(layers, registry, key);
    let required = |key: &str| -> anyhow::Result<(String, Source)> {
        text(key)?.ok_or_else(|| key_fault(key, CheckReason::NeedsOtherKey, format!("the setting {key} is required {why}")))
    };
    let (endpoint, endpoint_source) = required(&name("endpoint"))?;
    let (bucket, bucket_source) = required(&name("bucket"))?;
    let (access_key_id, access_key_source) = required(&name("accessKeyId"))?;
    let region = text(&name("region"))?;
    let prefix = text(&name("prefix"))?;
    let path_style = boolean(layers, registry, &name("pathStyle"))?.is_some_and(|(value, _)| value);
    S3Config::new(
        &endpoint,
        region.as_ref().map_or("us-east-1", |(value, _)| value.as_str()),
        &bucket,
        prefix.as_ref().map_or("", |(value, _)| value.as_str()),
        path_style,
        &access_key_id,
    )
    .map_err(|error| {
        let (key, from) = match error {
            S3ConfigError::Endpoint(_) => ("endpoint", Some(&endpoint_source)),
            S3ConfigError::Region => ("region", region.as_ref().map(|(_, source)| source)),
            S3ConfigError::Bucket => ("bucket", Some(&bucket_source)),
            S3ConfigError::Prefix => ("prefix", prefix.as_ref().map(|(_, source)| source)),
            S3ConfigError::AccessKeyId => ("accessKeyId", Some(&access_key_source)),
            // The IP endpoint needs the path style: the endpoint is what the rule is about.
            S3ConfigError::NeedsPathStyle => ("pathStyle", Some(&endpoint_source)),
        };
        // `S3ConfigError` names its keys as `files.s3.*`; the rule is told with the keys of this section.
        let message = error.to_string();
        let rule = message.strip_prefix(&format!("files.s3.{key}: ")).unwrap_or(&message).replace("files.s3.", &format!("{section}."));
        refusal(&name(key), from.unwrap_or(source), &rule)
    })
}

fn any_s3_key(layers: &Layers, registry: &Registry) -> bool {
    S3_PLAIN_KEYS.iter().any(|key| layers.raw(registry, key).is_some())
}

fn size_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}
