//! The settings of a start with the source of each value, for `GET operator/settings` (plan G16 PR 2, ruling 20). The
//! values come from the code of `config show`. It reads the layers and the registry that the start used.
use std::collections::BTreeSet;
use std::path::PathBuf;

use ferrobase_auth::config_secrets::{SecretSource, SecretView};
use ferrobase_auth::settings::AuthSettings;
use ferrobase_config::{EnvSource, Layers, Registry, Source};
use serde_json::Value;

use crate::app::Package;
use crate::config_command::{Entry, entries_in_use};

/// What the start of a server read. A later change of a file or of the environment does not change it, because a value
/// changes at a restart.
pub struct ConfigSnapshot {
    pub(crate) layers: Layers,
    pub(crate) registry: Registry,
    pub(crate) data: PathBuf,
    /// The settings of auth of the start: a second load would write the warnings of the start again.
    pub(crate) auth: AuthSettings,
    /// The installed set of the start: some defaults follow the packages.
    pub(crate) packages: Vec<Package>,
    /// The time of the start on the clock of auth, in ms.
    pub(crate) started_at: i64,
    /// The keys that had a stored secret at the start: `pending` of a secret that the start reads follows from them.
    pub(crate) stored_secrets: BTreeSet<String>,
}

/// Where a value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    /// A flag of the command line.
    Flag,
    /// The plan of a router or the supervisor of a shard.
    Supervisor,
    /// The environment of the process.
    Env,
    /// The `.env` file.
    Dotenv,
    /// The configuration file.
    File,
    /// The `package.json` of the app.
    PackageJson,
    /// A stored value.
    Database,
    /// No source gives a value.
    Default,
}

impl SourceKind {
    pub(crate) fn of(source: &Source) -> SourceKind {
        match source {
            Source::Flag(_) => SourceKind::Flag,
            Source::Supervisor(_) | Source::Env(_, EnvSource::Supervisor) => SourceKind::Supervisor,
            Source::Env(_, EnvSource::Process) => SourceKind::Env,
            Source::Env(_, EnvSource::File) => SourceKind::Dotenv,
            Source::File(_) => SourceKind::File,
            Source::Stored => SourceKind::Database,
            Source::Package => SourceKind::PackageJson,
            Source::Default => SourceKind::Default,
        }
    }
}

/// One key of the settings.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct KeyView {
    /// The dotted name.
    pub key: String,
    /// The value of the start; `None` for a secret.
    pub value: Option<Value>,
    /// True for a secret.
    pub secret: bool,
    /// Where the value comes from.
    pub source: SourceKind,
    /// True when a source other than the default gives a value.
    pub set: bool,
}

/// Each key of the registry of the start that is not a secret, with its value and its source.
///
/// # Errors
/// A value of the layers that does not fit its key.
pub fn key_views(snapshot: &ConfigSnapshot) -> anyhow::Result<Vec<KeyView>> {
    let ConfigSnapshot { layers, registry, data, auth, packages, started_at: _, stored_secrets: _ } = snapshot;
    let entries = entries_in_use(layers, registry, data, auth.clone(), packages)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Value { key, value, source, .. } => {
                let source = SourceKind::of(&source);
                Some(KeyView { key, value: Some(value), secret: false, source, set: source != SourceKind::Default })
            }
            Entry::Secret { .. } => None,
        })
        .collect())
}

/// The view of a secret: that it is set and its source, never its value.
pub(crate) fn secret_view(snapshot: &ConfigSnapshot, secret: &SecretView) -> KeyView {
    // The list of auth names a value of the supervisor as an env value; the layers know the difference.
    let supervised = matches!(
        snapshot.layers.secret_source(&snapshot.registry, &secret.key),
        Some(Source::Env(_, EnvSource::Supervisor) | Source::Supervisor(_))
    );
    let source = match secret.source {
        None => SourceKind::Default,
        Some(SecretSource::Env | SecretSource::EnvFile) if supervised => SourceKind::Supervisor,
        Some(SecretSource::Env) => SourceKind::Env,
        Some(SecretSource::EnvFile) => SourceKind::Dotenv,
        Some(SecretSource::Database) => SourceKind::Database,
    };
    KeyView { key: secret.key.clone(), value: None, secret: true, source, set: secret.source.is_some() }
}
