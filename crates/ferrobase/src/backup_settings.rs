//! The settings of backups (plan 1e-6 ruling 23): the keys `backup.*`, and the two secrets that come from the env only.
//! `backup.s3.secretAccessKey` is a secret key and `FERROBASE_BACKUP_KEY` is an env name, not a key: neither is read
//! into a setting, neither is in the configuration file, and neither is in a message or a `Debug` text. A refusal names
//! the key, its source and the rule; it never holds a value of a text key (only a schedule, which is no secret, is
//! quoted by the cron parser).
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail};
use ferrobase_config::{EnvSource, EnvValues, KeySpec, Layers, Level, Place, Registry, Source};
use ferrobase_js::CronSpec;
use ferrobase_s3::{S3Error, S3Secret};
use zeroize::Zeroizing;

use crate::file_settings::{refusal, s3_keys_of};
use crate::serve_settings::{scalar, whole};
use crate::stored_settings::{CheckReason, key_fault};

pub use ferrobase_backup::BACKUP_KEY_ENV;

/// The env name of the S3 secret of the backups, for the commands with no database (ruling 17).
pub const S3_SECRET_KEY: &str = "backup.s3.secretAccessKey";

/// The text of a missing S3 secret.
pub(crate) fn missing_secret_message() -> String {
    format!(
        "set the secret {S3_SECRET_KEY} (`ferrobase config secret set {S3_SECRET_KEY}`, or the env name {}) for backup.target = s3",
        Registry::env_name(S3_SECRET_KEY)
    )
}

/// A key of the backups: of the org, as each org has its own backups.
const fn backup_key_spec(key: &'static str, place: Place) -> KeySpec {
    KeySpec { key, place, repeat: false, level: Level::Org }
}

/// A path key of the backups: of the shard (plan 9-1), as a path of an org file could name the directory of another
/// org. Only the supervisor gives it.
const fn backup_path_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Shard }
}

/// The store of the sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupTargetChoice {
    /// A directory of this disk.
    Local {
        /// `backup.dir`.
        dir: PathBuf,
    },
    /// An S3 bucket.
    S3(Box<ferrobase_s3::S3Config>),
}

/// The settings of the backups (ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSettings {
    /// The schedule text, checked by `CronSpec::parse` (kept as text for `config show`).
    pub schedule: Option<String>,
    /// `backup.target`.
    pub target: BackupTargetChoice,
    /// `backup.keep`: the sets that stay.
    pub keep: usize,
    /// A `backup.s3.*` key is set while the target is local.
    pub s3_keys_unused: bool,
}

impl Default for BackupSettings {
    fn default() -> Self {
        BackupSettings { schedule: None, target: BackupTargetChoice::Local { dir: PathBuf::new() }, keep: 7, s3_keys_unused: false }
    }
}

impl BackupSettings {
    /// The eleven keys: ten deployment values and the secret `backup.s3.secretAccessKey`.
    ///
    /// A backup target belongs to one deployment (its owner record is in the target): two deployments must use different
    /// `backup.dir` values, or different `backup.s3.prefix` values (or buckets); a target that another deployment owns is
    /// refused.
    pub const KEYS: &'static [KeySpec] = &[
        backup_key_spec("backup.schedule", Place::Deployment),
        backup_key_spec("backup.target", Place::Deployment),
        backup_path_key("backup.dir"),
        backup_key_spec("backup.keep", Place::Deployment),
        backup_key_spec("backup.s3.endpoint", Place::Deployment),
        backup_key_spec("backup.s3.region", Place::Deployment),
        backup_key_spec("backup.s3.bucket", Place::Deployment),
        backup_key_spec("backup.s3.prefix", Place::Deployment),
        backup_key_spec("backup.s3.pathStyle", Place::Deployment),
        backup_key_spec("backup.s3.accessKeyId", Place::Deployment),
        backup_key_spec("backup.s3.secretAccessKey", Place::Secret),
    ];

    /// The default `backup.dir` of `data`: `<data>/backups/local`.
    #[must_use]
    pub fn default_dir(data: &Path) -> PathBuf {
        data.join("backups").join("local")
    }

    /// The settings of `data` (the default `backup.dir` is `<data>/backups/local`).
    ///
    /// # Errors
    /// A value that its rule refuses; the message names the key, its source and the rule.
    pub fn resolve(layers: &Layers, registry: &Registry, data: &Path) -> anyhow::Result<BackupSettings> {
        let schedule = resolve_schedule(layers, registry)?;
        let (target_text, target_source) = match scalar(layers, registry, "backup.target")? {
            None => ("local".to_owned(), None),
            Some((text, source)) => (text, Some(source)),
        };
        let keep = whole(layers, registry, "backup.keep", 1, MAX_KEEP)?.map_or(DEFAULT_KEEP, |(value, _)| value);
        let keep = usize::try_from(keep).map_err(|_| anyhow!("the setting backup.keep does not fit this machine"))?;
        let dir = resolve_dir(layers, registry, data)?;
        let (target, s3_keys_unused) = match (target_text.as_str(), target_source) {
            ("local", _) => (BackupTargetChoice::Local { dir }, any_s3_key(layers, registry)),
            ("s3", Some(source)) => {
                let why = format!("when backup.target is s3 ({})", source.describe("backup.target"));
                (BackupTargetChoice::S3(Box::new(s3_keys_of(layers, registry, "backup.s3", &why)?)), false)
            }
            (_, source) => return Err(refusal("backup.target", &source.unwrap_or(Source::Default), "must be local or s3")),
        };
        Ok(BackupSettings { schedule, target, keep, s3_keys_unused })
    }

    /// The backup key that `serve` needs at its start (the key of the env or the `.env` file). With `backup.target` s3 and
    /// a schedule it is required, because each set of an S3 target is encrypted.
    ///
    /// # Errors
    /// A key that is not valid, or no key with the S3 target and a schedule; the message never holds the text of a key.
    pub fn start_key(&self, env: &EnvValues) -> anyhow::Result<Option<ferrobase_backup::BackupKey>> {
        let key = backup_key(env)?;
        if key.is_none() && self.schedule.is_some() && matches!(self.target, BackupTargetChoice::S3(_)) {
            bail!(
                "set {BACKUP_KEY_ENV} (base64url of 32 bytes; `ferrobase backup new-key` makes one) for backup.target = s3 with a backup.schedule"
            );
        }
        Ok(key)
    }

    /// The S3 secret that `serve` needs at its start: with `backup.target` s3 and a schedule it is required. `present` is
    /// true when the env, the `.env` file or a stored value gives it.
    ///
    /// # Errors
    /// No secret with the S3 target and a schedule; the message holds no value.
    pub fn start_secret(&self, present: bool) -> anyhow::Result<()> {
        if !present && self.schedule.is_some() && matches!(self.target, BackupTargetChoice::S3(_)) {
            return Err(key_fault(S3_SECRET_KEY, CheckReason::NeedsOtherKey, missing_secret_message()));
        }
        Ok(())
    }

    /// The parsed schedule.
    #[must_use]
    pub fn cron(&self) -> Option<ferrobase_js::CronSpec> {
        self.schedule.as_deref().and_then(|text| CronSpec::parse(text).ok())
    }
}

/// The most sets that stay.
const MAX_KEEP: u64 = 1000;
/// The sets that stay when no layer gives `backup.keep`.
const DEFAULT_KEEP: u64 = 7;

/// The `backup.s3.*` keys that are not secret.
const S3_PLAIN_KEYS: [&str; 6] =
    ["backup.s3.endpoint", "backup.s3.region", "backup.s3.bucket", "backup.s3.prefix", "backup.s3.pathStyle", "backup.s3.accessKeyId"];

fn any_s3_key(layers: &Layers, registry: &Registry) -> bool {
    S3_PLAIN_KEYS.iter().any(|key| layers.raw(registry, key).is_some())
}

/// `backup.schedule`: a cron text that matches at least one time. A schedule is no secret, so the message holds the
/// field and its text, as the cron parser words them.
fn resolve_schedule(layers: &Layers, registry: &Registry) -> anyhow::Result<Option<String>> {
    let Some((text, source)) = scalar(layers, registry, "backup.schedule")? else { return Ok(None) };
    let spec = CronSpec::parse(&text).map_err(|error| refusal("backup.schedule", &source, &error.0))?;
    if spec.next_after(0).is_none() {
        return Err(refusal("backup.schedule", &source, "never matches a time"));
    }
    Ok(Some(text))
}

/// `backup.dir`: absolute, and it must not overlap the live data: not the data directory, not a parent of it, not below
/// `<data>/db`, `files`, `restore` or `replaced` (a set must never hold itself or live data). The part of each path that
/// exists is made canonical (a link is followed); `<data>/backups/...` stays allowed.
fn resolve_dir(layers: &Layers, registry: &Registry, data: &Path) -> anyhow::Result<PathBuf> {
    let Some((text, source)) = scalar(layers, registry, "backup.dir")? else { return Ok(BackupSettings::default_dir(data)) };
    let dir = PathBuf::from(&text);
    checked_dir(&dir, data).map_err(|why| refusal("backup.dir", &source, why))?;
    Ok(dir)
}

/// The places of the data directory that hold live data or the other backup roots: a target below one of them would hold
/// itself, or would be pruned by another backup.
const LIVE_PLACES: [&[&str]; 6] = [&["db"], &["files"], &["restore"], &["replaced"], &["backups", "pre-migration"], &["backups", "work"]];

/// The rule of `backup.dir`, for the check of the settings and again at each run (a link can appear later). It gives the
/// canonical path that was checked: the caller must open that path, not the raw text, so the checked path is the used path.
///
/// # Errors
/// The rule that the path breaks, as a text for a message (it holds no value).
pub fn checked_dir(dir: &Path, data: &Path) -> Result<PathBuf, &'static str> {
    if !dir.is_absolute() {
        return Err("must be an absolute path");
    }
    // The kernel resolves a `..` after a link, and a fold of the text does not: a path with one is refused.
    if dir.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err("must not hold a `..` part");
    }
    let data_dir = resolved(&std::path::absolute(data).unwrap_or_else(|_| data.to_path_buf()));
    let real_dir = resolved(dir);
    if real_dir == data_dir {
        return Err("must not be the data directory");
    }
    if data_dir.starts_with(&real_dir) {
        return Err("must not be a parent of the data directory: a set would hold itself");
    }
    let inside = |place: &&[&str]| real_dir.starts_with(place.iter().fold(data_dir.clone(), |path, part| path.join(part)));
    if LIVE_PLACES.iter().any(inside) {
        return Err(
            "must not be below the db, files, restore or replaced directory of the data directory, or backups/pre-migration or backups/work",
        );
    }
    Ok(real_dir)
}

/// `path` as the disk has it: the `.` and `..` parts folded, and the part that exists made canonical (a link is followed).
/// The part that does not exist yet is kept as it is.
fn resolved(path: &Path) -> PathBuf {
    let path = folded(path);
    let mut rest = Vec::new();
    let mut base = path.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(base) {
            return rest.iter().rev().fold(real, |out, part| out.join(part));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                base = parent;
            }
            _ => return path,
        }
    }
}

/// `path` with each `.` part dropped and each `..` part folded into the part before it.
fn folded(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The backup key of the env or the `.env` file, if set (ruling 3).
///
/// # Errors
/// A text that is not a backup key; the message names the env name and its place, never the text.
pub fn backup_key(env: &EnvValues) -> anyhow::Result<Option<ferrobase_backup::BackupKey>> {
    let Some((text, from)) = env.get(BACKUP_KEY_ENV) else { return Ok(None) };
    let place = match from {
        EnvSource::Process => "the process environment",
        EnvSource::Supervisor => "the env file of the supervisor",
        EnvSource::File => "the .env file",
    };
    // The error of the parser holds no part of the text.
    ferrobase_backup::BackupKey::parse(text).map(Some).map_err(|error| anyhow!("{BACKUP_KEY_ENV} of {place}: {error}"))
}

/// The S3 secret of the backups from the env and `.env` only (ruling 17).
pub struct EnvS3Secret {
    secret: Option<Zeroizing<String>>,
}

impl EnvS3Secret {
    /// The secret of `env`. An empty value is no secret.
    #[must_use]
    pub fn of(env: &EnvValues) -> Arc<EnvS3Secret> {
        let secret = env
            .get(&Registry::env_name(S3_SECRET_KEY))
            .filter(|(text, _)| !text.is_empty())
            .map(|(text, _)| Zeroizing::new(text.to_owned()));
        Arc::new(EnvS3Secret { secret })
    }
}

/// No value.
impl std::fmt::Debug for EnvS3Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvS3Secret").finish_non_exhaustive()
    }
}

impl S3Secret for EnvS3Secret {
    fn generation(&self) -> u64 {
        0
    }

    fn secret(&self) -> Result<Option<Zeroizing<String>>, S3Error> {
        Ok(self.secret.clone())
    }
}
