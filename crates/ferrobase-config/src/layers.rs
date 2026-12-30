//! The layers of sources of a key: flags, the process env, the `.env` file, the configuration file, the stored values
//! and `package.json` (spec section 5.2).
//!
//! A message names a key and its source, never a value. A secret key has no value here: it comes from the env, and the
//! layers only say where.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use crate::{
    AppKey, ConfigError, ConfigFile, EnvSource, EnvValues, FileValue, KeyInfo, Level, Place, Registry, app_key,
    app_keys::{app_value, value_to_refuse},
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
    /// The settings that the supervisor gives to an org of a shard (`set` of the open), with the key.
    Supervisor(String),
    /// An env name, and the place that gave it.
    Env(String, EnvSource),
    /// The configuration file.
    File(PathBuf),
    /// A stored value: a setting row of the database.
    Stored,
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
            Source::Supervisor(name) => format!("{name} of the settings of the supervisor"),
            Source::Env(name, EnvSource::Process) => format!("{name} of the process environment"),
            Source::Env(name, EnvSource::Supervisor) => format!("{name} of the env file of the supervisor"),
            Source::Env(name, EnvSource::File) => format!("{name} of the .env file"),
            Source::File(path) => format!("{} (the configuration file)", path.display()),
            Source::Package => format!("package.json ferrobase.{key}"),
            Source::Stored => "the database".to_string(),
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
    /// True when `set_flags` holds the settings of the supervisor of an org of a shard (plan 9-1, ruling 7): their
    /// source is then [`Source::Supervisor`].
    pub set_by_supervisor: bool,
    /// The process env (or the env file of the supervisor) and the `.env` file.
    pub env: EnvValues,
    /// The configuration file.
    pub file: Option<ConfigFile>,
    /// The stored values, by key. They rank below the configuration file and above `package.json`.
    pub stored: BTreeMap<String, Raw>,
    /// The stored rows that are not in use: key to reason.
    pub stored_ignored: BTreeMap<String, String>,
    /// The `package.json` of the app.
    pub package_json: serde_json::Value,
}

/// The flag keys, the env names, the path of the file, the stored keys and the word `package.json` only: no value and
/// no reason.
impl fmt::Debug for Layers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let flags: Vec<&str> = self.flags.iter().chain(&self.set_flags).map(|(key, _)| key.as_str()).collect();
        let package = if self.package_json.is_null() { "none" } else { "package.json" };
        f.debug_struct("Layers")
            .field("flags", &flags)
            .field("env", &self.env)
            .field("file", &self.file.as_ref().map(ConfigFile::path))
            .field("stored", &self.stored.keys().collect::<Vec<_>>())
            .field("stored_ignored", &self.stored_ignored.keys().collect::<Vec<_>>())
            .field("package_json", &package)
            .finish()
    }
}

/// A warning of the check of the keys of packages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWarning {
    /// `unknown_package_setting`.
    pub code: &'static str,
    /// The text: the key (shown by `shown_key`) and its source.
    pub message: String,
}

/// The env prefix of the section `pkg`.
const PKG_ENV_PREFIX: &str = "FERROBASE_PKG_";

/// True for the key `pkg`, or a key below it: the keys of the section `pkg` are judged by `check_packages`.
fn is_pkg_key(key: &str) -> bool {
    key == "pkg" || key.starts_with("pkg.")
}

/// The package of the env name `FERROBASE_PKG_<P>_<REST>`: the first word after `PKG`, in lower case.
fn env_package(name: &str) -> Option<String> {
    let word = name.strip_prefix(PKG_ENV_PREFIX)?.split('_').next()?;
    (!word.is_empty()).then(|| word.to_ascii_lowercase())
}

fn unknown_package_key(shown_name: &str) -> ConfigWarning {
    ConfigWarning {
        code: "unknown_package_setting",
        message: format!("{shown_name} is not a key of an added package: the package is not installed, or its name is wrong"),
    }
}

/// Judges the key `key` of the section `pkg` from `source`: an error for an undeclared key of an added package or a
/// secret in a place that must not hold it, a warning for a key of a package that was not added.
fn judge_key(registry: &Registry, key: &str, source: &Source, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
    if key == "pkg" {
        return Err(refuse(format!("the key pkg in {} is a section of packages and holds no value", source.describe(key))));
    }
    let package = key.strip_prefix("pkg.").and_then(|rest| rest.split('.').next());
    let Some(package) = package.filter(|package| registry.package_names().any(|added| added == *package)) else {
        let described = format!("the key {} in {}", shown(key), source.describe(key));
        warnings.push(unknown_package_key(&described));
        return Ok(());
    };
    match registry.spec(key) {
        Some(info) if info.place == Place::Secret => Err(secret_refusal(key, source)),
        Some(_) => Ok(()),
        None => Err(refuse(format!("the key {} in {} is not a key of the package {package}", shown(key), source.describe(key)))),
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

    /// Refuses a key of the shard ([`Level::Shard`]) in a file of an org of a shard (plan 9-1, ruling 8): the `.env`
    /// file, the configuration file and `package.json`. The settings and the env file of the supervisor may hold such a
    /// key; they are not checked here.
    ///
    /// The keys of `judged` are not refused here: the caller judges them (an org may narrow `fetch.allowCidr`).
    ///
    /// # Errors
    /// A `ConfigError` that starts with `shard_level_key` and names the key and the file, never the value.
    pub fn check_org_files(&self, registry: &Registry, judged: &[&str]) -> Result<(), ConfigError> {
        let of_shard = |key: &str| !judged.contains(&key) && registry.spec(key).is_some_and(|spec| spec.level == Level::Shard);
        let refused = |key: &str, source: &Source| {
            refuse(format!(
                "shard_level_key: the key {key} in {} is a key of the shard: only the supervisor sets it for an org",
                source.describe(key)
            ))
        };
        for (name, from) in self.env.names().filter(|(_, from)| *from == EnvSource::File) {
            if let Some(spec) = registry.by_env_name(name).filter(|spec| of_shard(spec.key)) {
                return Err(refused(spec.key, &Source::Env(name.to_string(), from)));
            }
        }
        if let Some(file) = &self.file
            && let Some(key) = file.entries().keys().find(|key| of_shard(key))
        {
            return Err(refused(key, &Source::File(file.path().to_path_buf())));
        }
        if let Some(spec) = registry.keys().find(|spec| of_shard(spec.key) && value_to_refuse(&self.package_json, spec.key).is_some()) {
            return Err(refused(spec.key, &Source::Package));
        }
        Ok(())
    }

    /// Checks each key and env name of the section `pkg` against the package keys of `registry`. A key of an added
    /// package that the package does not declare is an error; a key of another package is a warning.
    ///
    /// # Errors
    /// The first undeclared key of an added package, with its source.
    pub fn check_packages(&self, registry: &Registry) -> Result<Vec<ConfigWarning>, ConfigError> {
        let mut warnings = Vec::new();
        self.check_package_flags(registry, &mut warnings)?;
        self.check_package_env(registry, &mut warnings)?;
        self.check_package_file(registry, &mut warnings)?;
        self.check_package_json(registry, &mut warnings)?;
        Ok(warnings)
    }

    fn check_package_flags(&self, registry: &Registry, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let named = self.flags.iter().map(|(key, _)| (key, false));
        let set = self.set_flags.iter().map(|(key, _)| (key, true));
        for (key, is_set) in named.chain(set).filter(|(key, _)| is_pkg_key(key)) {
            let source = self.flag_source(key, is_set);
            judge_key(registry, key, &source, warnings)?;
            let count = counts.entry(key).or_default();
            *count += 1;
            if *count > 1 {
                return Err(refuse(format!(
                    "the key {} is given more than one time on the command line ({})",
                    shown(key),
                    source.describe(key)
                )));
            }
        }
        Ok(())
    }

    fn check_package_env(&self, registry: &Registry, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
        for (name, from) in self.env.names().filter(|(name, _)| name.starts_with(PKG_ENV_PREFIX)) {
            let source = Source::Env(name.to_string(), from);
            let package = env_package(name);
            let added = package.as_ref().is_some_and(|package| registry.package_names().any(|added| added == package));
            if !added {
                warnings.push(unknown_package_key(&source.describe("")));
                continue;
            }
            if registry.by_env_name(name).is_none() {
                let package = package.unwrap_or_default();
                return Err(refuse(format!("{} is not the env name of a key of the package {package}", source.describe(""))));
            }
        }
        Ok(())
    }

    fn check_package_file(&self, registry: &Registry, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
        let Some(file) = &self.file else { return Ok(()) };
        let source = Source::File(file.path().to_path_buf());
        // A secret is refused first, as `check_file` does for a core secret.
        for key in file.entries().keys().filter(|key| is_pkg_key(key)) {
            let secret = registry
                .keys()
                .find(|spec| spec.place == Place::Secret && spec.package.is_some() && (spec.key == key || is_below(key, spec.key)));
            if let Some(secret) = secret {
                return Err(secret_refusal(secret.key, &source));
            }
        }
        for (key, value) in file.entries().iter().filter(|(key, _)| is_pkg_key(key)) {
            if *value == FileValue::Table {
                // A table is a path to the keys, whose leaves are judged; a declared key must not be a table.
                if registry.spec(key).is_some() {
                    return Err(one_json_string(key, &source));
                }
                continue;
            }
            judge_key(registry, key, &source, warnings)?;
        }
        Ok(())
    }

    fn check_package_json(&self, registry: &Registry, warnings: &mut Vec<ConfigWarning>) -> Result<(), ConfigError> {
        let pkg = app_key(&self.package_json, AppKey::Pkg).map_err(|_| refuse("package.json ferrobase must be an object".to_string()))?;
        let Some(section) = pkg.filter(|value| !value.is_null()) else {
            return Ok(());
        };
        let Some(packages) = section.as_object() else {
            return Err(refuse("ferrobase.pkg in package.json must be an object of packages".to_string()));
        };
        for (package, value) in packages.iter().filter(|(_, value)| !value.is_null()) {
            let Some(keys) = value.as_object() else {
                judge_key(registry, &format!("pkg.{package}"), &Source::Package, warnings)?;
                continue;
            };
            for key in keys.iter().filter(|(_, value)| !value.is_null()).map(|(key, _)| format!("pkg.{package}.{key}")) {
                judge_key(registry, &key, &Source::Package, warnings)?;
            }
        }
        Ok(())
    }

    /// Removes the stored values of `keys` from this layer. It does not change the database.
    pub fn drop_stored(&mut self, keys: &[&str]) {
        for key in keys {
            self.stored.remove(*key);
        }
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
        if let Some(raw) = self.stored.get(key) {
            return Some((raw.clone(), Source::Stored));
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
        if set && self.set_by_supervisor {
            return Source::Supervisor(shown(key).to_string());
        }
        let named = if set { None } else { self.flag_names.get(key).cloned() };
        Source::Flag(named.unwrap_or_else(|| format!("--set {}", shown(key))))
    }

    fn flag_value(&self, spec: KeyInfo<'_>) -> Option<(Raw, Source)> {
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

    /// The value of `ferrobase.<key>` in `package.json`, when it is there and is not null and its section is a key of
    /// the one list ([`AppKey`]).
    fn package_value(&self, key: &str) -> Option<&serde_json::Value> {
        app_value(&self.package_json, key)
    }

    fn check_flags(&self, registry: &Registry) -> Result<(), ConfigError> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let named = self.flags.iter().map(|(key, _)| (key, false));
        let set = self.set_flags.iter().map(|(key, _)| (key, true));
        for (key, is_set) in named.chain(set) {
            if is_pkg_key(key) {
                continue;
            }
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
                && !name.starts_with(PKG_ENV_PREFIX)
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
        for key in file.entries().keys().filter(|key| !is_pkg_key(key)) {
            let secret = registry.spec(key).filter(|spec| spec.place == Place::Secret).map(|spec| spec.key);
            let below = registry.keys().find(|spec| spec.place == Place::Secret && is_below(key, spec.key)).map(|spec| spec.key);
            if let Some(secret) = secret.or(below) {
                return Err(secret_refusal(secret, &source));
            }
        }
        for (key, value) in file.entries().iter().filter(|(key, _)| !is_pkg_key(key)) {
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
        for spec in registry.keys().filter(|spec| spec.package.is_none()) {
            // Also below a section that is not in the list: such a value is never read, but a secret or a deployment
            // value in package.json is named as one.
            if value_to_refuse(&self.package_json, spec.key).is_none() {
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
