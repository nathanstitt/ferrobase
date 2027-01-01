//! The npm settings (plan 4g, ruling 14): the default registry, a registry for each scope, a token for each registry
//! host, and the size limit of an unpacked package; also the git hosts and their tokens. A token is a secret: it comes
//! from the caller (env, `.env` file or the stored secrets), is a `Zeroizing<String>`, and is never in a message, a
//! `Debug` text or a log line.
use std::fmt;

use anyhow::anyhow;
use ferrobase_config::{KeySpec, Layers, Level, Place, Raw, Registry};
use ferrobase_packages::npm::{NpmError, RegistrySettings, UnpackLimits, git::GitSettings};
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

/// `packages.npmRegistry`, `packages.npmScopes` (repeat), `packages.maxUnpackedMb`, `packages.gitHosts` (repeat)
/// (Deployment); `packages.npmToken`, `packages.npmTokens` (repeat), `packages.gitTokens` (repeat) (Secret) (ruling 14).
/// Each is a key of the org: the packages of an org are its own.
pub const KEYS: &[KeySpec] = &[
    KeySpec { key: "packages.npmRegistry", place: Place::Deployment, repeat: false, level: Level::Org },
    KeySpec { key: "packages.npmScopes", place: Place::Deployment, repeat: true, level: Level::Org },
    KeySpec { key: "packages.maxUnpackedMb", place: Place::Deployment, repeat: false, level: Level::Org },
    KeySpec { key: "packages.npmToken", place: Place::Secret, repeat: false, level: Level::Org },
    KeySpec { key: "packages.npmTokens", place: Place::Secret, repeat: true, level: Level::Org },
    KeySpec { key: "packages.gitHosts", place: Place::Deployment, repeat: true, level: Level::Org },
    KeySpec { key: "packages.gitTokens", place: Place::Secret, repeat: true, level: Level::Org },
];

/// The key of the hosts of the list secret `key`: `None` for a key that holds one value. Each repeated secret key of
/// [`KEYS`] has one (a unit test checks it); the secret store and [`NpmSettings::resolve`] compare hosts by it.
pub(crate) fn item_key_of(key: &str) -> Option<ferrobase_auth::config_secrets::ItemKey> {
    // A git host has the default port of its own scheme (80 for loopback, else 443); an npm host drops both.
    match key {
        "packages.npmTokens" => Some(ferrobase_packages::npm::host_token_key),
        "packages.gitTokens" => Some(ferrobase_packages::npm::git::git_token_key),
        _ => None,
    }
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
    /// The items `host=token` of `packages.gitTokens`.
    pub git_tokens: Vec<Zeroizing<String>>,
}

impl fmt::Debug for NpmSecrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NpmSecrets")
            .field("default_token", &self.default_token.is_some())
            .field("host_tokens", &self.host_tokens.len())
            .field("git_tokens", &self.git_tokens.len())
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
    /// The git hosts and their tokens.
    pub git: GitSettings,
}

impl NpmSettings {
    /// The settings from the layers and the secrets that the caller read. `allow` is `fetch.allowCidr` (ruling 13).
    ///
    /// # Errors
    /// `invalid_config` (a limit out of 1..=4096, a bad scope, host or token item; the message names the item up to its
    /// `=` and never a token), `npm_registry_not_tls`.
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
        for (item, from) in list_items(layers, registry, "packages.npmScopes")? {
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
        let git = git_settings(layers, registry, &secrets.git_tokens, max_bytes)?.with_allow(allow.clone());
        Ok(NpmSettings { registry: settings.with_allow(allow), limits: UnpackLimits { max_bytes, max_entries: MAX_TARBALL_ENTRIES }, git })
    }
}

/// The hosts of `packages.gitHosts` and the tokens of `packages.gitTokens`.
fn git_settings(layers: &Layers, registry: &Registry, tokens: &[Zeroizing<String>], max_bytes: u64) -> anyhow::Result<GitSettings> {
    let mut git = git_hosts(layers, registry, max_bytes)?;
    for (index, host, token) in git_host_tokens(tokens)? {
        git = git.with_token(host, Zeroizing::new(token.to_string())).map_err(|error| git_token_refusal(index, host, &error))?;
    }
    Ok(git)
}

/// Refuses an item `<host>=<token>` of `packages.gitTokens` (`config secret set`) whose host a start with `layers` would
/// refuse, with the text of that start: a host that is not built in and has no item of `packages.gitHosts`, or any
/// host while `packages.gitHosts` does not read. An item that is not `<git host>=<token>` is left to the secret store,
/// which refuses it with its own text. No message holds the token.
///
/// # Errors
/// `invalid_config`.
pub(crate) fn check_git_token_item(layers: &Layers, registry: &Registry, item: &str) -> anyhow::Result<()> {
    let Some((host, token)) = item.split_once('=') else { return Ok(()) };
    if ferrobase_packages::npm::git::git_token_key(host).is_none() || token.is_empty() || token.contains(char::is_control) {
        return Ok(());
    }
    // The archive limit plays no part in the check of a host.
    let git = git_hosts(layers, registry, 0)?;
    git.with_token(host, Zeroizing::new(token.to_string())).map(drop).map_err(|error| git_token_refusal(0, host, &error))
}

/// The refusal of the item `index` (from 0) of `packages.gitTokens`, whose host is `host`.
fn git_token_refusal(index: usize, host: &str, error: &NpmError) -> anyhow::Error {
    crate::invalid_config(format!("the setting packages.gitTokens: {}: {}", item_name(index, host), error.message))
}

/// The hosts of `packages.gitHosts`, with no token.
fn git_hosts(layers: &Layers, registry: &Registry, max_bytes: u64) -> anyhow::Result<GitSettings> {
    let mut git = GitSettings::new(max_bytes);
    for (index, (item, from)) in list_items(layers, registry, "packages.gitHosts")?.into_iter().enumerate() {
        // As for a token item: an item with no `=` can hold a token by mistake, so nothing of it is printed.
        let Some((host, kind)) = item.split_once('=') else {
            return Err(crate::invalid_config(format!(
                "the setting packages.gitHosts ({from}): item {} is not <host>[:<port>]=<kind>",
                index + 1
            )));
        };
        git = git.with_host(host, kind.trim()).map_err(|error| {
            let name = item_name(index, host);
            crate::invalid_config(format!("the setting packages.gitHosts ({from}): {name}: {}", error.message))
        })?;
    }
    Ok(git)
}

/// The items `<host>=<token>` of `packages.gitTokens`, each as (index, host, token). The token is checked here; the
/// host is checked by the settings that take it. No message holds a token.
fn git_host_tokens(items: &[Zeroizing<String>]) -> anyhow::Result<Vec<(usize, &str, &str)>> {
    let key = "packages.gitTokens";
    let mut hosts = std::collections::BTreeSet::new();
    let mut found = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        // An item without `=` can be a bare token: nothing of it is printed.
        let Some((host, token)) = item.split_once('=') else {
            return Err(crate::invalid_config(format!(
                "the setting {key}: item {} is not <host>=<token> (the items of an env value are separated by commas, so a \
                 token must not hold a comma)",
                index + 1
            )));
        };
        if token.is_empty() {
            return Err(crate::invalid_config(format!("the setting {key}: {} has no token", item_name(index, host))));
        }
        if token.contains(char::is_control) {
            return Err(crate::invalid_config(format!("the setting {key}: {} holds a control character", item_name(index, host))));
        }
        // The one key that the secret store uses: `h` and `h:443` are one host.
        if let Some(one) = ferrobase_packages::npm::git::git_token_key(host)
            && !hosts.insert(one.clone())
        {
            return Err(crate::invalid_config(format!("the setting {key}: the host \"{}\" is given twice", clipped(&one))));
        }
        found.push((index, host, token));
    }
    Ok(found)
}

/// How a message names the item of `host`: by the host, or by its place when the text is not a host (it can hold the
/// credentials of a URL).
fn item_name(index: usize, host: &str) -> String {
    if ferrobase_packages::npm::host_token_key(host).is_some() {
        format!("the item of \"{}\"", clipped(host))
    } else {
        format!("item {}", index + 1)
    }
}

/// The items of the list key `key` with the source of each: a repeat key from the env is one value split on `,`.
fn list_items(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Vec<(String, String)>> {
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
        let repeated: std::collections::BTreeSet<&str> = keys.iter().map(String::as_str).collect();
        assert_eq!(repeated, std::collections::BTreeSet::from(["packages.npmTokens", "packages.gitTokens"]));
        let all: Vec<String> = registry.secret_keys().map(String::from).collect();
        let found: Vec<String> = super::repeat_keys_of(&all).into_keys().collect();
        assert_eq!(found.iter().map(String::as_str).collect::<std::collections::BTreeSet<_>>(), repeated);
    }

    /// The store keys a git token item as the git settings do: `localhost:443` is not `localhost`.
    #[test]
    fn a_git_token_item_has_the_key_of_the_git_settings() {
        let git = super::item_key_of("packages.gitTokens").unwrap();
        let npm = super::item_key_of("packages.npmTokens").unwrap();
        assert_eq!((git("localhost:443"), npm("localhost:443")), (Some("localhost:443".to_owned()), Some("localhost".to_owned())));
        assert_eq!(git("h.example:80"), Some("h.example:80".to_owned()));
        assert!(super::item_key_of("packages.npmToken").is_none());
        let items = ["localhost:443=a", "localhost=b"].map(|item| zeroize::Zeroizing::new(item.to_owned()));
        assert_eq!(super::git_host_tokens(&items).map(|found| found.len()).ok(), Some(2));
    }
}
