//! The settings and secrets of the installed packages as `pkg.<package>.<key>` (plan 4b, ruling 12): the keys join the
//! registry after the app loads, the layers are checked against them, and each setting is parsed by its declared type.
use std::{collections::BTreeMap, sync::Arc};

use ferrobase_config::{ConfigError, ConfigWarning, Layers, PackageKey, Raw, Registry};
use ferrobase_js::PackageConfig;
use ferrobase_packages::{
    manifest::{ConfigKey, ConfigType},
    rust::{duration_ms, full_key},
};
use serde_json::Value;

use crate::app::Package;
use crate::stored_settings::{CheckReason, key_fault};

/// The settings of each installed package, typed (ruling 12).
pub struct PackageSettings {
    /// The value of each declared setting of each package: the value of the layers, else the default, else none.
    pub config: Arc<PackageConfig>,
    /// A key of a package that is not installed (`unknown_package_setting`): the caller logs each one.
    pub warnings: Vec<ConfigWarning>,
    /// The full key of each secret of each installed package: auth keeps the env values of these keys.
    pub secret_keys: Vec<String>,
    /// The secrets that an installed Rust package requires: a change of one needs a restart (ruling 16).
    pub restart_keys: std::collections::BTreeSet<String>,
}

/// Adds the keys of each installed package to `registry`, checks the layers, and parses each value by its type.
///
/// # Errors
/// An undeclared key of an installed package, a secret in the configuration file or in `package.json`, or two keys with one
/// env name (the error of the config crate); `package_setting_invalid` with the key and the source (never the value) for a
/// value that is not of the type of its key.
pub fn resolve_package_settings(installed: &[Package], layers: &Layers, registry: &mut Registry) -> anyhow::Result<PackageSettings> {
    add_keys(installed, registry)?;
    let warnings = layers.check_packages(registry)?;
    let mut packages = BTreeMap::new();
    let mut secret_keys = Vec::new();
    for package in installed {
        let mut values = BTreeMap::new();
        for (key, declared) in &package.manifest.config {
            values.insert(key.clone(), value_of(layers, registry, package, key, declared)?);
        }
        packages.insert(package.name.clone(), values);
        secret_keys.extend(package.manifest.secrets.keys().map(|key| full_key(package.name.as_str(), key)));
    }
    let restart_keys = installed
        .iter()
        .filter_map(|package| Some((package, package.rust()?.decl())))
        .flat_map(|(package, decl)| {
            decl.required
                .iter()
                .filter(|key| package.manifest.secrets.contains_key(**key))
                .map(|key| full_key(package.name.as_str(), key))
                .collect::<Vec<_>>()
        })
        .collect();
    Ok(PackageSettings { config: Arc::new(PackageConfig::new(packages)), warnings, secret_keys, restart_keys })
}

/// Adds the keys of each of `packages` to `registry`. A package whose keys are there already is left as it is.
pub(crate) fn add_keys(packages: &[Package], registry: &mut Registry) -> Result<(), ConfigError> {
    for package in packages {
        if registry.package_names().any(|added| added == package.name.as_str()) {
            continue;
        }
        let settings = package.manifest.config.keys().map(|key| PackageKey { key: key.clone(), secret: false });
        let secrets = package.manifest.secrets.keys().map(|key| PackageKey { key: key.clone(), secret: true });
        registry.add_package_keys(package.name.as_str(), &settings.chain(secrets).collect::<Vec<_>>())?;
    }
    Ok(())
}

/// The default, as written, that a manifest declares for the setting with the full key `key`.
pub(crate) fn declared_default(packages: &[Package], key: &str) -> Option<Value> {
    let mut declared = packages
        .iter()
        .flat_map(|package| package.manifest.config.iter().map(move |(name, declared)| (full_key(package.name.as_str(), name), declared)));
    declared.find(|(full, _)| full == key).and_then(|(_, declared)| declared.default.clone())
}

/// The value of one setting: from the layers, else the default of the declaration.
fn value_of(layers: &Layers, registry: &Registry, package: &Package, key: &str, declared: &ConfigKey) -> anyhow::Result<Option<Value>> {
    let full = full_key(package.name.as_str(), key);
    let Some((raw, source)) = layers.raw(registry, &full) else {
        return Ok(declared.default.as_ref().map(|default| default_of(declared.key_type, default)));
    };
    let parsed = match &raw {
        Raw::Texts(items) if items.len() == 1 => parse_text(declared.key_type, &items[0]),
        Raw::Texts(_) => None,
        Raw::Json(value) => parse_json(declared.key_type, value),
    };
    match parsed {
        Some(value) => Ok(Some(value)),
        // The text names the key, the source and the type, never the value: it can be a secret typed in the wrong place.
        None => {
            let message =
                format!("package_setting_invalid: the key {full} from {} is not {}", source.describe(&full), type_words(declared.key_type));
            Err(key_fault(&full, CheckReason::NotValid, message))
        }
    }
}

/// The default of a setting: the manifest check made sure that it has the type (a `duration` is a text of `duration_ms`).
fn default_of(key_type: ConfigType, default: &Value) -> Value {
    match (key_type, default.as_str().and_then(duration_ms)) {
        (ConfigType::Duration, Some(ms)) => Value::from(ms),
        _ => default.clone(),
    }
}

/// A text of the env, a flag or the configuration file, parsed by `key_type`; `None` for a text of another form.
fn parse_text(key_type: ConfigType, text: &str) -> Option<Value> {
    match key_type {
        ConfigType::String => Some(Value::String(text.to_string())),
        ConfigType::Int => text.parse::<i64>().ok().map(Value::from),
        ConfigType::Bool => match text {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        ConfigType::Duration => duration_ms(text).map(Value::from),
    }
}

/// A value of `package.json`, which has the JSON type; a `duration` is a text.
fn parse_json(key_type: ConfigType, value: &Value) -> Option<Value> {
    match key_type {
        ConfigType::String => value.is_string().then(|| value.clone()),
        ConfigType::Int => value.as_i64().map(Value::from),
        ConfigType::Bool => value.is_boolean().then(|| value.clone()),
        ConfigType::Duration => value.as_str().and_then(duration_ms).map(Value::from),
    }
}

fn type_words(key_type: ConfigType) -> &'static str {
    match key_type {
        ConfigType::String => "a string",
        ConfigType::Int => "an int",
        ConfigType::Bool => "a bool",
        ConfigType::Duration => "a duration (a number and a unit: 250ms, 30s, 5m, 2h, 7d)",
    }
}
