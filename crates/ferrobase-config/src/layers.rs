//! The layers of sources of a key: flags, the process env, the `.env` file, the configuration file and `package.json`
//! (spec section 5.2).
//!
//! A message names a key and its source, never a value. A secret key has no value here: it comes from the env, and the
//! layers only say where.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use crate::{
    ConfigError, ConfigFile, EnvSource, EnvValues, FileValue, KeySpec, Place, Registry,
    registry::{is_below, shown_key as shown},
};

/// A value as a layer gives it.
#[derive(Clone, PartialEq)]
pub enum Raw {
    /// The texts of a flag, of the env or of the file; more than one for a list.
    Texts(Vec<String>),
    /// A value of `package.json`.
    Json(serde_json::Value),
}

/// The variant and the count only: a value can hold a secret.
impl fmt::Debug for Raw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Raw::Texts(items) => f.debug_tuple("Texts").field(&items.len()).finish(),
            Raw::Json(_) => f.write_str("Json"),
        }
    }
}

/// Where a value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A flag, as written: `--public-url` or `--set <key>`.
    Flag(String),
    /// An env name, and the place that gave it.
    Env(String, EnvSource),
    /// The configuration file.
    File(PathBuf),
    /// `package.json`.
    Package,
    /// The default of the key.
    Default,
}

impl Source {
    /// The source in the words of a message.
    #[must_use]
    pub fn describe(&self, key: &str) -> String {
        match self {
            Source::Flag(name) => format!("the flag {name}"),
            Source::Env(name, EnvSource::Process) => format!("{name} of the process environment"),
            Source::Env(name, EnvSource::File) => format!("{name} of the .env file"),
            Source::File(path) => format!("{} (the configuration file)", path.display()),
            Source::Package => format!("package.json ferrobase.{key}"),
            Source::Default => "the default".to_string(),
        }
    }
}

/// The sources of a start, in the order of spec 5.2.
#[derive(Clone, Default)]
pub struct Layers {
    /// The flags of the command line: `(key, value)`.
    pub flags: Vec<(String, String)>,
    /// The name of each named flag, by key (`http.publicUrl` is `--public-url`). It names the source of a value of
    /// `flags` only.
    pub flag_names: BTreeMap<String, String>,
    /// The `--set <key>=<value>` flags. A value here has the source `--set <key>` also when the key has a named flag,
    /// so that a message names the flag that the operator typed. It ranks as `flags`.
    pub set_flags: Vec<(String, String)>,
    /// The process env and the `.env` file.
    pub env: EnvValues,
    /// The configuration file.
    pub file: Option<ConfigFile>,
    /// The `package.json` of the app.
    pub package_json: serde_json::Value,
}

/// The flag keys, the env names, the path of the file and the word `package.json` only: no value.
impl fmt::Debug for Layers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let flags: Vec<&str> = self.flags.iter().chain(&self.set_flags).map(|(key, _)| key.as_str()).collect();
        let package = if self.package_json.is_null() { "none" } else { "package.json" };
        f.debug_struct("Layers")
            .field("flags", &flags)
            .field("env", &self.env)
            .field("file", &self.file.as_ref().map(ConfigFile::path))
            .field("package_json", &package)
            .finish()
    }
}

fn refuse(message: String) -> ConfigError {
    ConfigError { message }
}

/// The refusal of a secret key in a source that must not hold it.
fn secret_refusal(key: &str, source: &Source) -> ConfigError {
    refuse(format!(
        "the key {key} is a secret and must not be set in {}: give it as {} in the environment or the .env file, or run `ferrobase config secret set {key}`",
        source.describe(key),
        Registry::env_name(key)
    ))
}

fn one_json_string(key: &str, source: &Source) -> ConfigError {
    refuse(format!("the key {key} in {} is a table: give {key} as one JSON string", source.describe(key)))
}

impl Layers {
    /// Refuses the layers that break a rule of spec 5.2 and 5.3.
    ///
    /// # Errors
    /// A `ConfigError` that names the key and its source, never the value.
    pub fn check(&self, registry: &Registry) -> Result<(), ConfigError> {
        self.check_flags(registry)?;
        self.check_env(registry)?;
        self.check_file(registry)?;
        self.check_package(registry)
    }

    /// The value of `key` and its source: the first layer that has it. A secret key has none.
    #[must_use]
    pub fn raw(&self, registry: &Registry, key: &str) -> Option<(Raw, Source)> {
        let spec = registry.spec(key)?;
        if spec.place == Place::Secret {
            return None;
        }
        if let Some(found) = self.flag_value(spec) {
            return Some(found);
        }
        let name = Registry::env_name(key);
        if let Some((value, from)) = self.env.get(&name) {
            return Some((Raw::Texts(vec![value.to_string()]), Source::Env(name, from)));
        }
        if let Some(file) = &self.file {
            let texts = match file.entries().get(key) {
                Some(FileValue::Text(text)) => Some(vec![text.clone()]),
                Some(FileValue::List(items)) => Some(items.clone()),
                Some(FileValue::Table) | None => None,
            };
            if let Some(texts) = texts {
                return Some((Raw::Texts(texts), Source::File(file.path().to_path_buf())));
            }
        }
        if spec.place == Place::Deployment {
            return None;
        }
        self.package_value(key).map(|value| (Raw::Json(value.clone()), Source::Package))
    }

    /// Where the value of a secret key is set: the env or the `.env` file.
    #[must_use]
    pub fn secret_source(&self, registry: &Registry, key: &str) -> Option<Source> {
        if registry.spec(key)?.place != Place::Secret {
            return None;
        }
        let name = Registry::env_name(key);
        let (_, from) = self.env.get(&name)?;
        Some(Source::Env(name, from))
    }

    /// The flag of `key` as it was written: the named flag, else `--set <key>`.
    fn flag_source(&self, key: &str, set: bool) -> Source {
        let named = if set { None } else { self.flag_names.get(key).cloned() };
        Source::Flag(named.unwrap_or_else(|| format!("--set {}", shown(key))))
    }

    fn flag_value(&self, spec: KeySpec) -> Option<(Raw, Source)> {
        let given = |flags: &[(String, String)]| -> Vec<String> {
            flags.iter().filter(|(key, _)| key == spec.key).map(|(_, value)| value.clone()).collect()
        };
        let (mut texts, set) = match given(&self.flags) {
            named if !named.is_empty() => (named, false),
            _ => (given(&self.set_flags), true),
        };
        if texts.is_empty() {
            return None;
        }
        if spec.repeat && !set {
            texts.extend(given(&self.set_flags));
        }
        if !spec.repeat {
            texts.truncate(1);
        }
        Some((Raw::Texts(texts), self.flag_source(spec.key, set)))
    }

    /// The value of `ferrobase.<key>` in `package.json`, when it is there and is not null.
    fn package_value(&self, key: &str) -> Option<&serde_json::Value> {
        let mut at = self.package_json.get("ferrobase")?;
        for part in key.split('.') {
            at = at.get(part)?;
        }
        (!at.is_null()).then_some(at)
    }

    fn check_flags(&self, registry: &Registry) -> Result<(), ConfigError> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let named = self.flags.iter().map(|(key, _)| (key, false));
        let set = self.set_flags.iter().map(|(key, _)| (key, true));
        for (key, is_set) in named.chain(set) {
            let source = self.flag_source(key, is_set);
            let Some(spec) = registry.spec(key) else {
                return Err(refuse(format!("{} names the key {}, which does not exist", source.describe(key), shown(key))));
            };
            if spec.place == Place::Secret {
                return Err(secret_refusal(key, &source));
            }
            let count = counts.entry(spec.key).or_default();
            *count += 1;
            if *count > 1 && !spec.repeat {
                return Err(refuse(format!("the key {key} is given more than one time on the command line ({})", source.describe(key))));
            }
        }
        Ok(())
    }

    fn check_env(&self, registry: &Registry) -> Result<(), ConfigError> {
        for (name, from) in self.env.names() {
            if registry.by_env_name(name).is_none()
                && registry.is_section_env_name(name)
                && !registry.is_family_env_name(name)
                && !registry.is_ignored_env_name(name)
                && !registry.is_allowed_env_name(name)
            {
                let source = Source::Env(name.to_string(), from);
                return Err(refuse(format!(
                    "{} starts with the env prefix of a section and is not the name of a key",
                    source.describe("")
                )));
            }
        }
        Ok(())
    }

    fn check_file(&self, registry: &Registry) -> Result<(), ConfigError> {
        let Some(file) = &self.file else { return Ok(()) };
        let source = Source::File(file.path().to_path_buf());
        // A secret is refused first: the other refusals would hide it until the next run.
        for key in file.entries().keys() {
            let secret = registry.spec(key).filter(|spec| spec.place == Place::Secret).map(|spec| spec.key);
            let below = registry.keys().find(|spec| spec.place == Place::Secret && is_below(key, spec.key)).map(|spec| spec.key);
            if let Some(secret) = secret.or(below) {
                return Err(secret_refusal(secret, &source));
            }
        }
        for (key, value) in file.entries() {
            if let Some(spec) = registry.spec(key) {
                if spec.place == Place::Secret {
                    return Err(secret_refusal(key, &source));
                }
                if *value == FileValue::Table {
                    return Err(one_json_string(key, &source));
                }
                continue;
            }
            if let Some(parent) = registry.keys().find(|spec| is_below(key, spec.key)) {
                if parent.place == Place::Secret {
                    return Err(secret_refusal(parent.key, &source));
                }
                return Err(one_json_string(parent.key, &source));
            }
            // A table that is a section or a part of the path of a key is not a key; its leaves are checked.
            if *value == FileValue::Table && registry.keys().any(|spec| is_below(spec.key, key)) {
                continue;
            }
            return Err(refuse(format!("the key {} in {} is not a known key", shown(key), source.describe(key))));
        }
        Ok(())
    }

    fn check_package(&self, registry: &Registry) -> Result<(), ConfigError> {
        for spec in registry.keys() {
            if self.package_value(spec.key).is_none() {
                continue;
            }
            match spec.place {
                Place::Start => {}
                Place::Secret => return Err(secret_refusal(spec.key, &Source::Package)),
                Place::Deployment => {
                    return Err(refuse(format!(
                        "the key {} is a value of the deployment and must not be set in {}: give it with a flag, in the environment or in the configuration file",
                        spec.key,
                        Source::Package.describe(spec.key)
                    )));
                }
            }
        }
        Ok(())
    }
}
