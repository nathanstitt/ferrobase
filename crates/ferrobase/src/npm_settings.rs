//! The npm settings (plan 4g, ruling 14): the default registry, a registry for each scope, a token for each registry
//! host, and the size limit of an unpacked package. A token is a secret: it comes from the caller (env, `.env` file or
//! the stored secrets), is a `Zeroizing<String>`, and is never in a message, a `Debug` text or a log line.
use std::fmt;

use anyhow::anyhow;
use ferrobase_config::{KeySpec, Layers, Level, Place, Raw, Registry};
use ferrobase_packages::npm::{NpmError, RegistrySettings, UnpackLimits};
use ipnet::IpNet;
use zeroize::Zeroizing;

use crate::serve_settings::{scalar, whole};

/// The default registry (`packages.npmRegistry`).
pub const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org/";
/// The default of `packages.maxUnpackedMb`.
pub const DEFAULT_MAX_UNPACKED_MB: u64 = 256;
/// The largest `packages.maxUnpackedMb`.
const MAX_UNPACKED_MB: u64 = 4096;
/// The most entries of one tarball (ruling 12).
const MAX_TARBALL_ENTRIES: u32 = 100_000;

/// `packages.npmRegistry`, `packages.npmScopes` (repeat), `packages.maxUnpackedMb` (Deployment); `packages.npmToken`,
/// `packages.npmTokens` (repeat) (Secret) (ruling 14). Each is a key of the org: the packages of an org are its own.
pub const KEYS: &[KeySpec] = &[
    KeySpec { key: "packages.npmRegistry", place: Place::Deployment, repeat: false, level: Level::Org },
    KeySpec { key: "packages.npmScopes", place: Place::Deployment, repeat: true, level: Level::Org },
    KeySpec { key: "packages.maxUnpackedMb", place: Place::Deployment, repeat: false, level: Level::Org },
    KeySpec { key: "packages.npmToken", place: Place::Secret, repeat: false, level: Level::Org },
    KeySpec { key: "packages.npmTokens", place: Place::Secret, repeat: true, level: Level::Org },
];

/// The key of the hosts of the list secret `key`: `None` for a key that holds one value. Each repeated secret key of
/// [`KEYS`] has one (a unit test checks it); the secret store and [`NpmSettings::resolve`] compare hosts by it.
pub(crate) fn item_key_of(key: &str) -> Option<ferrobase_auth::config_secrets::ItemKey> {
    (key == "packages.npmTokens").then_some(ferrobase_packages::npm::host_token_key as ferrobase_auth::config_secrets::ItemKey)
}

/// The list keys among `secret_keys`, each with its host key function. Every path that makes an auth service calls it, so
/// that none reads a list secret as one value.
pub(crate) fn repeat_keys_of(secret_keys: &[String]) -> std::collections::BTreeMap<String, ferrobase_auth::config_secrets::ItemKey> {
    secret_keys.iter().filter_map(|key| Some((key.clone(), item_key_of(key)?))).collect()
}

/// The secrets that the caller read (env, `.env`, `_secrets`). `Debug` shows none.
pub struct NpmSecrets {
    /// `packages.npmToken`: the token of the default registry.
    pub default_token: Option<Zeroizing<String>>,
    /// The items `host=token` of `packages.npmTokens`.
    pub host_tokens: Vec<Zeroizing<String>>,
}

impl fmt::Debug for NpmSecrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NpmSecrets")
            .field("default_token", &self.default_token.is_some())
            .field("host_tokens", &self.host_tokens.len())
            .finish()
    }
}

/// The resolved settings of one start or operation. `Debug` never shows a token.
#[derive(Debug)]
pub struct NpmSettings {
    /// The registries and their tokens.
    pub registry: RegistrySettings,
    /// The limits of one unpack.
    pub limits: UnpackLimits,
}

impl NpmSettings {
    /// The settings from the layers and the secrets that the caller read. `allow` is `fetch.allowCidr` (ruling 13).
    ///
    /// # Errors
    /// `invalid_config` (a limit out of 1..=4096, a bad scope or host item; the message names the item up to its `=`
    /// and never a token), `npm_registry_not_tls`.
    pub fn resolve(layers: &Layers, registry: &Registry, secrets: NpmSecrets, allow: Vec<IpNet>) -> anyhow::Result<NpmSettings> {
        let max_mb = whole(layers, registry, "packages.maxUnpackedMb", 1, MAX_UNPACKED_MB)
            .map_err(|error| crate::invalid_config(format!("{error:#}")))?
            .map_or(DEFAULT_MAX_UNPACKED_MB, |(value, _)| value);
        let max_bytes = max_mb.saturating_mul(1024 * 1024);
        let (default, source) = match scalar(layers, registry, "packages.npmRegistry")? {
            Some((text, source)) => (text, Some(source)),
            None => (DEFAULT_REGISTRY.to_string(), None),
        };
        let mut settings = RegistrySettings::new(&default, secrets.default_token, max_bytes).map_err(|error| {
            let from = source.as_ref().map_or_else(|| "the default".to_string(), |source| source.describe("packages.npmRegistry"));
            refusal(&as_invalid_config(error), "packages.npmRegistry", &from)
        })?;
        for (item, from) in scope_items(layers, registry)? {
            let Some((scope, url)) = item.split_once('=').filter(|(scope, _)| scope.trim().starts_with('@')) else {
                let name = item.split('=').next().unwrap_or_default();
                return Err(crate::invalid_config(format!(
                    "the setting packages.npmScopes ({from}): \"{}\" is not @<scope>=<registry URL>",
                    clipped(name)
                )));
            };
            settings = settings
                .with_scope(scope.trim(), url.trim())
                .map_err(|error| refusal(&as_invalid_config(error), "packages.npmScopes", &from))?;
        }
        let mut hosts = std::collections::BTreeSet::new();
        for (index, item) in secrets.host_tokens.iter().enumerate() {
            // An item without `=` can be a bare token: nothing of it is printed.
            let Some((host, token)) = item.split_once('=') else {
                return Err(crate::invalid_config(format!(
                    "the setting packages.npmTokens: item {} is not <host>=<token> (the items of an env value are separated by \
                     commas, so a token must not hold a comma)",
                    index + 1
                )));
            };
            if token.is_empty() {
                return Err(crate::invalid_config(format!(
                    "the setting packages.npmTokens: the item of \"{}\" has no token",
                    clipped(host)
                )));
            }
            if token.contains(char::is_control) {
                return Err(crate::invalid_config(format!(
                    "the setting packages.npmTokens: the token of \"{}\" holds a control character",
                    clipped(host)
                )));
            }
            // The one key that the secret store uses: `h` and `h:443` are one host.
            if let Some(key) = ferrobase_packages::npm::host_token_key(host)
                && !hosts.insert(key.clone())
            {
                return Err(crate::invalid_config(format!(
                    "the setting packages.npmTokens: the host \"{}\" is given twice",
                    clipped(&key)
                )));
            }
            settings = settings
                .with_host_token(host.trim(), Zeroizing::new(token.to_string()))
                .map_err(|error| anyhow!("{}: the setting packages.npmTokens: {}", error.code, error.message))?;
        }
        Ok(NpmSettings { registry: settings.with_allow(allow), limits: UnpackLimits { max_bytes, max_entries: MAX_TARBALL_ENTRIES } })
    }
}

/// The items of `packages.npmScopes` with the source of each: a repeat key from the env is one value split on `,`.
fn scope_items(layers: &Layers, registry: &Registry) -> anyhow::Result<Vec<(String, String)>> {
    let key = "packages.npmScopes";
    let Some((raw, source)) = layers.raw(registry, key) else { return Ok(Vec::new()) };
    let Raw::Texts(texts) = raw else {
        return Err(crate::invalid_config(format!("the setting {key} ({}): must be a list of texts", source.describe(key))));
    };
    let from = source.describe(key);
    Ok(texts
        .iter()
        .flat_map(|text| text.split(','))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| (item.to_string(), from.clone()))
        .collect())
}

/// `text` cut at 60 characters and escaped, so a message never holds raw input.
fn clipped(text: &str) -> String {
    text.chars().take(60).flat_map(char::escape_debug).collect()
}

/// `error` with the code `invalid_config`, unless it is the TLS rule, which keeps its own code.
fn as_invalid_config(error: NpmError) -> NpmError {
    if error.code == "npm_registry_not_tls" { error } else { NpmError { code: "invalid_config", ..error } }
}

/// A refusal with the code of `error`, the key and the source.
fn refusal(error: &NpmError, key: &str, source: &str) -> anyhow::Error {
    // `invalid_config` is a refusal of the settings, which a shard reads by its type.
    if error.code == "invalid_config" {
        return crate::invalid_config(format!("the setting {key} ({source}): {}", error.message));
    }
    anyhow!("{}: the setting {key} ({source}): {}", error.code, error.message)
}

#[cfg(test)]
mod tests {
    /// Each list secret key of the registry has a host key function, so no path reads it as one value.
    #[test]
    fn each_list_secret_key_has_a_host_key() {
        let registry = crate::serve_settings::registry().unwrap();
        let keys: Vec<String> = registry.repeat_secret_keys().map(String::from).collect();
        assert_eq!(keys, ["packages.npmTokens"]);
        let all: Vec<String> = registry.secret_keys().map(String::from).collect();
        let found: Vec<String> = super::repeat_keys_of(&all).into_keys().collect();
        assert_eq!(found, keys);
    }
}
