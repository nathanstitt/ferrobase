//! The stored values of the operator (plan G16 PR 3): the static list of the keys that a write may store, the read of the
//! rows of `_settings` at a start, and the fallback of a section that does not pass the checks of a start with them.
//!
//! A stored value must never stop a start: an operator may have no shell. There is one exception (C1). The env or
//! `.env` sets a secret of a section, the deployment makes an endpoint necessary, and only a stored value gives it: the
//! stored endpoint is not in use, and the start stops, as the secret must not go to a host that a role chose.
//!
//! A row that is not in use stays in the table; only the layer drops it. No line of the log holds a value.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::Context as _;
use ferrobase_auth::operator::TokenStepUp;
use ferrobase_config::{EnvValues, Layers, Place, Raw, Registry, Source, shown_key};
use ferrobase_data::connection;
use rusqlite::Connection;
use serde_json::Value;

use crate::{
    app::Package,
    backup_settings::{BackupSettings, S3_SECRET_KEY},
    mail_settings::{MailSettings, MailTransport},
    operation::record::{database_file, has_table},
    upgrade_settings::UpgradeSettings,
};

/// The key of the step-up of API tokens. An ignored stored value of it gives [`TokenStepUp::Required`], never a lower
/// layer.
pub(crate) const TOKEN_STEP_UP: &str = "api.tokenStepUp";

/// When a written value is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applies {
    /// After the write.
    Now,
    /// After a restart.
    Restart,
}

/// The checks of a start that read the values of a key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckSection {
    /// `api.tokenStepUp`.
    Api,
    /// `upgrades.*`.
    Upgrades,
    /// `backup.*`.
    Backup,
    /// `mail.*`.
    Mail,
    /// `pkg.<package>.*`.
    Package(String),
}

impl CheckSection {
    /// The name of the section, as the operator groups have it.
    pub(crate) fn name(&self) -> String {
        match self {
            CheckSection::Api => "api".into(),
            CheckSection::Upgrades => "upgrades".into(),
            CheckSection::Backup => "backup".into(),
            CheckSection::Mail => "mail".into(),
            CheckSection::Package(package) => format!("pkg.{package}"),
        }
    }
}

/// A key that a write may store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowEntry {
    /// The checks of the key.
    pub section: CheckSection,
    /// When a written value is in use. A secret that a Rust package requires needs a restart; the list does not know it.
    pub applies: Applies,
    /// The value is a secret: it is stored in `_secrets`, never in `_settings`.
    pub secret: bool,
    /// The key can send a secret of its section to another host.
    pub endpoint: bool,
    /// The value shows only to a caller who may write it.
    pub sensitive: bool,
}

/// A core key of the list.
fn core_entry(key: &str) -> Option<AllowEntry> {
    let (section, applies, secret, endpoint) = match key {
        TOKEN_STEP_UP => (CheckSection::Api, Applies::Now, false, false),
        "upgrades.auto" | "upgrades.window" | "upgrades.timeZone" => (CheckSection::Upgrades, Applies::Now, false, false),
        "backup.schedule" | "backup.keep" => (CheckSection::Backup, Applies::Restart, false, false),
        "backup.target"
        | "backup.s3.bucket"
        | "backup.s3.endpoint"
        | "backup.s3.region"
        | "backup.s3.prefix"
        | "backup.s3.pathStyle"
        | "backup.s3.accessKeyId" => (CheckSection::Backup, Applies::Restart, false, true),
        "backup.s3.secretAccessKey" => (CheckSection::Backup, Applies::Now, true, false),
        "mail.from" | "mail.replyTo" => (CheckSection::Mail, Applies::Restart, false, false),
        "mail.transport"
        | "mail.smtp.host"
        | "mail.smtp.port"
        | "mail.smtp.security"
        | "mail.smtp.username"
        | "mail.smtp.pool"
        | "mail.smtp.timeoutSeconds" => (CheckSection::Mail, Applies::Restart, false, true),
        "mail.smtp.password" => (CheckSection::Mail, Applies::Now, true, false),
        _ => return None,
    };
    let sensitive = matches!(key, "mail.smtp.username" | "mail.smtp.host" | "backup.s3.accessKeyId" | "backup.s3.endpoint");
    Some(AllowEntry { section, applies, secret, endpoint, sensitive })
}

/// The entry of `key`: a core key of the list, or a key `pkg.<package>.<key>` that `registry` declares for an installed
/// package. A list (a repeat key) is never on the list.
#[must_use]
pub fn allow_entry(key: &str, registry: &Registry) -> Option<AllowEntry> {
    let spec = registry.spec(key).filter(|spec| !spec.repeat)?;
    let secret = spec.place == Place::Secret;
    match spec.package {
        Some(package) => Some(AllowEntry {
            section: CheckSection::Package(package.to_owned()),
            applies: Applies::Restart,
            secret,
            endpoint: !secret,
            sensitive: false,
        }),
        None => core_entry(key).filter(|entry| entry.secret == secret),
    }
}

/// The package and the short key of `pkg.<package>.<key>`.
fn package_of(key: &str) -> Option<&str> {
    let (package, short) = key.strip_prefix("pkg.")?.split_once('.')?;
    (!package.is_empty() && !short.is_empty()).then_some(package)
}

/// The rows of `_settings` that are settings (a key with a `.`; the others are settings of the org).
#[derive(Debug, Clone, Default)]
pub struct StoredRows {
    /// The rows whose value is JSON.
    pub rows: BTreeMap<String, StoredRow>,
    /// The rows whose value is not JSON; the value here is `null`.
    pub not_json: BTreeMap<String, StoredRow>,
    /// The database could not be read, so the rows are not known.
    pub unread: bool,
}

/// One stored value.
#[derive(Debug, Clone)]
pub struct StoredRow {
    /// The value.
    pub value: Value,
    /// The time of the write, in ms.
    pub updated_at: i64,
    /// The id of the user who wrote it.
    pub updated_by: Option<String>,
}

/// The stored rows of the database of `data`, read with no file made or changed. It never fails: a database that cannot
/// be read gives no row, `unread` and one `error` line. The connection closes before this returns.
#[must_use]
pub fn read_rows(data: &Path) -> StoredRows {
    try_read(data).unwrap_or_else(|error| {
        tracing::error!(
            event = "stored_settings_unread",
            error = %format!("{error:#}"),
            "stored_settings_unread: the stored settings cannot be read, so none is in use"
        );
        StoredRows { unread: true, ..StoredRows::default() }
    })
}

fn try_read(data: &Path) -> anyhow::Result<StoredRows> {
    let Some(file) = database_file(data)? else { return Ok(StoredRows::default()) };
    let conn = connection::open_unchanged(&file, false).with_context(|| format!("cannot open {} to read", file.display()))?;
    if !has_table(&conn, "_settings")? {
        return Ok(StoredRows::default());
    }
    Ok(rows_in(&conn)?)
}

/// The rows of `_settings` that are settings, on a connection of a database that has the table.
pub(crate) fn rows_in(conn: &Connection) -> rusqlite::Result<StoredRows> {
    let mut stored = StoredRows::default();
    let mut statement = conn.prepare("SELECT key, value, updated_at, updated_by FROM _settings WHERE instr(key, '.') > 0")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (key, text): (String, String) = (row.get(0)?, row.get(1)?);
        let (updated_at, updated_by) = (row.get(2)?, row.get(3)?);
        match ferrobase_json::from_str(&text) {
            Ok(value) => stored.rows.insert(key, StoredRow { value, updated_at, updated_by }),
            Err(_) => stored.not_json.insert(key, StoredRow { value: Value::Null, updated_at, updated_by }),
        };
    }
    Ok(stored)
}

/// A stored value as a layer gives it: a text, a number or true or false is read as the env reads it, so that each key
/// has one parser.
#[must_use]
pub fn raw_of(value: &Value) -> Raw {
    match value {
        Value::String(text) => Raw::Texts(vec![text.clone()]),
        Value::Number(_) | Value::Bool(_) => Raw::Texts(vec![value.to_string()]),
        Value::Null | Value::Array(_) | Value::Object(_) => Raw::Json(value.clone()),
    }
}

pub(crate) fn token_step_up_of(raw: &Raw) -> Option<TokenStepUp> {
    match raw {
        Raw::Texts(texts) if texts.len() == 1 => TokenStepUp::parse(&texts[0]),
        Raw::Json(Value::String(text)) => TokenStepUp::parse(text),
        Raw::Texts(_) | Raw::Json(_) => None,
    }
}

fn ignore(ignored: &mut BTreeMap<String, String>, key: &str, reason: &'static str) {
    tracing::error!(event = "stored_setting_ignored", key = shown_key(key), reason, "stored_setting_ignored: a stored value is not in use");
    ignored.insert(key.to_owned(), reason.to_owned());
}

/// The stored layer of `data` and the rows that are not in use, for `serve_settings::layers`. A key `pkg.*` is judged
/// later, when the keys of the packages are known ([`settle_packages`]).
pub(crate) fn layer(data: &Path) -> (BTreeMap<String, Raw>, BTreeMap<String, String>) {
    let stored = read_rows(data);
    let (mut layer, mut ignored) = (BTreeMap::new(), BTreeMap::new());
    let values = stored.rows.into_iter().map(|(key, row)| (key, Some(raw_of(&row.value))));
    for (key, raw) in values.chain(stored.not_json.into_keys().map(|key| (key, None))) {
        let known = core_entry(&key).is_some_and(|entry| !entry.secret) || package_of(&key).is_some();
        if !known {
            ignore(&mut ignored, &key, "off_allowlist");
            continue;
        }
        let reason = match &raw {
            None => Some("not_json"),
            Some(raw) if key == TOKEN_STEP_UP && token_step_up_of(raw).is_none() => Some("invalid_value"),
            Some(_) => None,
        };
        if let Some(reason) = reason {
            ignore(&mut ignored, &key, reason);
        }
        // Fail-closed: an ignored row of the step-up stays in the layer as `required`, so that no lower `off` applies.
        let raw = if reason.is_some() && key == TOKEN_STEP_UP { Some(Raw::Texts(vec!["required".into()])) } else { raw };
        if let (Some(raw), true) = (raw, reason.is_none() || key == TOKEN_STEP_UP) {
            layer.insert(key, raw);
        }
    }
    (layer, ignored)
}

/// What the check of a section reads apart from the layers.
pub struct CheckContext<'a> {
    /// The data directory.
    pub data: &'a Path,
    /// The env of the start.
    pub env: &'a EnvValues,
    /// The host of the public URL; `None` before the settings of auth are read, and then no SMTP config is checked.
    pub public_host: Option<&'a str>,
    /// The installed packages; empty for a command with no app.
    pub packages: &'a [Package],
    /// The keys that have a stored secret.
    pub stored_secrets: &'a BTreeSet<String>,
}

/// Why a check of a section refuses a key, in a closed set of words that a client gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckReason {
    /// The value of the key does not fit its rule.
    NotValid,
    /// The key has no value, and another key makes it required.
    NeedsOtherKey,
}

impl CheckReason {
    /// The word of the reason.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            CheckReason::NotValid => "not_valid",
            CheckReason::NeedsOtherKey => "needs_other_key",
        }
    }
}

/// The refusal of one key by a resolver of settings. Its text is that of the start. Only `key` and `reason` can go to a
/// client, as the text can quote a value.
#[derive(Debug)]
pub struct KeyFault {
    key: String,
    reason: CheckReason,
    message: String,
}

impl std::fmt::Display for KeyFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for KeyFault {}

/// The error of a resolver that refuses `key`.
pub(crate) fn key_fault(key: &str, reason: CheckReason, message: String) -> anyhow::Error {
    anyhow::Error::new(KeyFault { key: key.to_owned(), reason, message })
}

/// The refusal of the check of a section.
#[derive(Debug)]
pub struct CheckError {
    /// The key of the section that the check refused and why, when the check can tell it. The key is one of the registry.
    pub fault: Option<(String, CheckReason)>,
    /// The error of the check. It names keys and sources and can quote a value: it goes to no client.
    pub cause: anyhow::Error,
}

/// Each check of a start that can stop it for the values of `section`. The start fallback and a write use it, so that a
/// written value never stops the next start.
///
/// # Errors
/// The refusal of the check.
pub fn check_section(section: &CheckSection, layers: &Layers, registry: &Registry, ctx: &CheckContext) -> Result<(), CheckError> {
    run_check(section, layers, registry, ctx).map_err(|cause| {
        let prefix = format!("{}.", section.name());
        let fault = cause
            .downcast_ref::<KeyFault>()
            .filter(|fault| fault.key.starts_with(&prefix) && registry.spec(&fault.key).is_some())
            .map(|fault| (fault.key.clone(), fault.reason));
        CheckError { fault, cause }
    })
}

fn run_check(section: &CheckSection, layers: &Layers, registry: &Registry, ctx: &CheckContext) -> anyhow::Result<()> {
    match section {
        // The parse of the key alone: a load of the settings of auth would write the warnings of the start again.
        CheckSection::Api => match layers.raw(registry, TOKEN_STEP_UP) {
            Some((raw, source)) if token_step_up_of(&raw).is_none() => Err(key_fault(
                TOKEN_STEP_UP,
                CheckReason::NotValid,
                format!("the setting {TOKEN_STEP_UP} ({}): must be required or off", source.describe(TOKEN_STEP_UP)),
            )),
            _ => Ok(()),
        },
        CheckSection::Upgrades => UpgradeSettings::check(layers, registry),
        CheckSection::Backup => {
            let backup = BackupSettings::resolve(layers, registry, ctx.data)?;
            backup.start_key(ctx.env)?;
            let from_env = ctx.env.get(&Registry::env_name(S3_SECRET_KEY)).is_some();
            backup.start_secret(from_env || ctx.stored_secrets.contains(S3_SECRET_KEY))
        }
        CheckSection::Mail => {
            let mail = MailSettings::resolve(layers, registry)?;
            match ctx.public_host {
                Some(host) if mail.transport == MailTransport::Smtp => mail.smtp_config(host).map(drop),
                _ => Ok(()),
            }
        }
        CheckSection::Package(name) => {
            let packages: Vec<Package> = ctx.packages.iter().filter(|package| package.name.as_str() == name).cloned().collect();
            crate::package_settings::resolve_package_settings(&packages, layers, &mut registry.clone()).map(drop)
        }
    }
}

/// The rule of which stored values are not in use, for the start and for a write: the stored keys of each of `sections`
/// that does not pass its check with them and passes it without them. A section that fails also without them has another
/// cause: its rows stay, so that the real error shows. `api.tokenStepUp` is not judged here: it is settled earlier, when
/// the layers are read. It changes nothing and writes no line.
#[must_use]
pub fn sections_to_drop(
    layers: &Layers,
    registry: &Registry,
    ctx: &CheckContext,
    sections: &[CheckSection],
) -> Vec<(CheckSection, Vec<String>)> {
    let mut drops = Vec::new();
    for section in sections.iter().filter(|section| **section != CheckSection::Api) {
        let keys: Vec<String> = layers
            .stored
            .keys()
            .filter(|key| match section {
                CheckSection::Package(name) => package_of(key) == Some(name.as_str()),
                _ => core_entry(key).is_some_and(|entry| entry.section == *section),
            })
            .cloned()
            .collect();
        if keys.is_empty() || check_section(section, layers, registry, ctx).is_ok() {
            continue;
        }
        let mut without = layers.clone();
        without.drop_stored(&keys.iter().map(String::as_str).collect::<Vec<_>>());
        if check_section(section, &without, registry, ctx).is_ok() {
            drops.push((section.clone(), keys));
        }
    }
    drops
}

/// The secret of `section` that the env or the `.env` file sets, and its source.
pub(crate) fn deployment_secret<'a>(registry: &'a Registry, layers: &Layers, section: &CheckSection) -> Option<(&'a str, Source)> {
    let prefix = format!("{}.", section.name());
    registry
        .keys()
        .filter(|spec| spec.place == Place::Secret && spec.key.starts_with(&prefix))
        .find_map(|spec| layers.secret_source(registry, spec.key).map(|source| (spec.key, source)))
}

/// The stored endpoint keys of each of `sections` that has a secret of the deployment (C1): a role that chose the host
/// while it could write the secret must not get the secret that the deployment sets later. The start and the read of a
/// value leave them out; a write of them is refused.
pub(crate) fn locked_endpoints(layers: &Layers, registry: &Registry, sections: &[CheckSection]) -> Vec<(CheckSection, Vec<String>)> {
    sections
        .iter()
        .filter(|section| deployment_secret(registry, layers, section).is_some())
        .filter_map(|section| {
            let keys: Vec<String> = layers
                .stored
                .keys()
                .filter(|key| allow_entry(key, registry).is_some_and(|entry| entry.endpoint && entry.section == *section))
                .cloned()
                .collect();
            (!keys.is_empty()).then(|| (section.clone(), keys))
        })
        .collect()
}

/// Drops the rows of `locked_endpoints` and then those that [`sections_to_drop`] names from the layer (never from the
/// table), with one `error` line for each section and reason. Gives the dropped keys with the reason.
pub fn fall_back(
    layers: &mut Layers,
    registry: &Registry,
    ctx: &CheckContext,
    sections: &[CheckSection],
) -> BTreeMap<String, &'static str> {
    let mut dropped = BTreeMap::new();
    for (section, keys) in locked_endpoints(layers, registry, sections) {
        drop_section(layers, &section, &keys, "endpoint_locked", None);
        dropped.extend(keys.into_iter().map(|key| (key, "endpoint_locked")));
    }
    for (section, keys) in sections_to_drop(layers, registry, ctx, sections) {
        drop_section(layers, &section, &keys, "section_check", None);
        dropped.extend(keys.into_iter().map(|key| (key, "section_check")));
    }
    dropped
}

/// Takes the stored values `keys` of `section` out of the layer, with one `error` line. `cause` is a fixed code of the
/// failure that led to it.
fn drop_section(layers: &mut Layers, section: &CheckSection, keys: &[String], reason: &'static str, cause: Option<&'static str>) {
    let shown: Vec<&str> = keys.iter().map(|key| shown_key(key)).collect();
    // The message of the failed check is not written: it can quote a value.
    tracing::error!(
        event = "stored_settings_ignored",
        section = %section.name(),
        keys = %shown.join(", "),
        reason,
        cause,
        "stored_settings_ignored: the start cannot use stored values of a section, so they are not in use"
    );
    layers.drop_stored(&keys.iter().map(String::as_str).collect::<Vec<_>>());
    layers.stored_ignored.extend(keys.iter().map(|key| (key.clone(), reason.to_owned())));
}

/// For a start whose S3 backup target the probe refuses: when a stored value of `backup.*` is in use, drops all of them,
/// so that the start goes on with the target of the deployment. False when no stored value is in use: the refusal is
/// then the deployment's own, and the start stops.
pub(crate) fn drop_after_probe(layers: &mut Layers, registry: &Registry, cause: &'static str) -> bool {
    let keys: Vec<String> =
        layers.stored.keys().filter(|key| core_entry(key).is_some_and(|entry| entry.section == CheckSection::Backup)).cloned().collect();
    let in_use = keys.iter().any(|key| layers.raw(registry, key).is_some_and(|(_, source)| source == Source::Stored));
    if in_use {
        drop_section(layers, &CheckSection::Backup, &keys, "probe_failed", Some(cause));
    }
    in_use
}

/// Records that the start does not use the stored secret `key`, with one `error` line. The row stays in the table.
pub(crate) fn reject_stored_secret(layers: &mut Layers, key: &str, cause: &'static str) {
    tracing::error!(
        event = "stored_secret_rejected",
        key,
        cause,
        "stored_secret_rejected: the start cannot use the stored secret, so no backup is scheduled in this run; set the secret again and restart"
    );
    layers.stored_ignored.insert(key.to_owned(), "stored_secret_rejected".to_owned());
}

/// The keys that have a stored secret in the database of `data`, read with no file made or changed. A database that cannot
/// be read gives no key: the read of the stored values has its line for that.
fn secret_rows(data: &Path) -> BTreeSet<String> {
    let read = || -> anyhow::Result<BTreeSet<String>> {
        let Some(file) = database_file(data)? else { return Ok(BTreeSet::new()) };
        let conn = connection::open_unchanged(&file, false)?;
        if !has_table(&conn, "_secrets")? {
            return Ok(BTreeSet::new());
        }
        let mut statement = conn.prepare("SELECT key FROM _secrets")?;
        let keys = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    };
    read().unwrap_or_default()
}

/// [`fall_back`] for the sections of the core, for a caller that is about to resolve them.
pub(crate) fn fall_back_core(
    layers: &mut Layers,
    registry: &Registry,
    data: &Path,
    public_host: Option<&str>,
) -> BTreeMap<String, &'static str> {
    let env = layers.env.clone();
    let stored_secrets = secret_rows(data);
    let ctx = CheckContext { data, env: &env, public_host, packages: &[], stored_secrets: &stored_secrets };
    fall_back(layers, registry, &ctx, &[CheckSection::Upgrades, CheckSection::Backup, CheckSection::Mail])
}

/// The stored rows `pkg.*`, when the installed packages are known: drops each row that no package declares as a setting,
/// then [`fall_back`]s each package.
///
/// # Errors
/// The keys of the packages clash, as `resolve_package_settings` refuses them.
pub(crate) fn settle_packages(layers: &mut Layers, registry: &Registry, data: &Path, packages: &[Package]) -> anyhow::Result<()> {
    if !layers.stored.keys().any(|key| package_of(key).is_some()) {
        return Ok(());
    }
    let mut registry = registry.clone();
    crate::package_settings::add_keys(packages, &mut registry)?;
    let unknown: Vec<String> = layers
        .stored
        .keys()
        .filter(|key| package_of(key).is_some() && allow_entry(key, &registry).is_none_or(|entry| entry.secret))
        .cloned()
        .collect();
    layers.drop_stored(&unknown.iter().map(String::as_str).collect::<Vec<_>>());
    for key in &unknown {
        ignore(&mut layers.stored_ignored, key, "unknown_key");
    }
    let sections: BTreeSet<CheckSection> =
        layers.stored.keys().filter_map(|key| package_of(key).map(|name| CheckSection::Package(name.to_owned()))).collect();
    let env = layers.env.clone();
    // The check of a package reads no secret.
    let ctx = CheckContext { data, env: &env, public_host: None, packages, stored_secrets: &BTreeSet::new() };
    fall_back(layers, &registry, &ctx, &sections.into_iter().collect::<Vec<_>>());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings screen reads this flag from the snapshot of the start.
    #[test]
    fn a_rejected_stored_secret_is_marked_as_ignored() {
        let mut layers = Layers::default();
        reject_stored_secret(&mut layers, "backup.s3.secretAccessKey", "backup_target_refused");
        assert_eq!(layers.stored_ignored.get("backup.s3.secretAccessKey").map(String::as_str), Some("stored_secret_rejected"));
    }
}
