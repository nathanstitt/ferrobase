//! The registry of the keys of a deployment: which keys exist, where each may be set, and the env name of each.

use std::collections::{BTreeMap, BTreeSet};

/// Where a key may be set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A value that the server reads at start, from the file, the env or a flag.
    Start,
    /// A value of the deployment: env or flag only, never the file `package.json`.
    Deployment,
    /// A secret: env or the `.env` file only. Its value is never shown.
    Secret,
}

/// The level of a key when one process serves many orgs (plan 9-1, ruling 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// A key of the process: its port, its TLS, its listeners, its disk, its Sentry and the sizes of server code. In a
    /// shard, only the supervisor sets it; an org must not set it in its own files or with an admin write
    /// (`shard_level_key`).
    Shard,
    /// A key of one org: the org may set it in its own files.
    Org,
}

/// One key of the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    /// The dotted name, such as `serverCode.writeRuntimes`.
    pub key: &'static str,
    /// Where the key may be set.
    pub place: Place,
    /// True when the key holds a list that the flag or the env gives one item at a time.
    pub repeat: bool,
    /// The level of the key in a shard. Each key has one: a new key must choose it.
    pub level: Level,
}

/// One key of a package (ruling 12): a setting or a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageKey {
    /// The short key.
    pub key: String,
    /// True for a secret.
    pub secret: bool,
}

/// A key of the registry, core or package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyInfo<'a> {
    /// The dotted name, such as `serverCode.writeRuntimes` or `pkg.crm.syncDays`.
    pub key: &'a str,
    /// Where the key may be set.
    pub place: Place,
    /// True when the key holds a list that the flag or the env gives one item at a time.
    pub repeat: bool,
    /// The package of a key `pkg.<package>.<key>`; `None` for a core key.
    pub package: Option<&'a str>,
    /// The level of the key in a shard. The key of a package is always of the org.
    pub level: Level,
}

/// What the registry keeps for a key.
#[derive(Debug, Clone)]
struct Entry {
    place: Place,
    repeat: bool,
    package: Option<String>,
    level: Level,
}

/// A registry that the rules refuse, or a value that does not fit its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// The cause, with the names of the keys involved. It never holds a secret value.
    pub message: String,
}

/// The message only: it never holds a secret value.
impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// An env family: the names `<prefix>…<suffix>` that are not keys, such as the secret of a provider.
#[derive(Debug, Clone)]
struct Family {
    prefix: &'static str,
    suffix: &'static str,
}

/// The keys, in key order, with the lookups of their env names and sections.
#[derive(Debug, Clone)]
pub struct Registry {
    keys: BTreeMap<String, Entry>,
    by_env: BTreeMap<String, String>,
    /// The packages whose keys were added.
    packages: BTreeSet<String>,
    /// The env prefix of each section, such as `FERROBASE_SERVER_CODE_`.
    section_prefixes: Vec<String>,
    families: Vec<Family>,
    /// Env names of keys that the command does not read (see [`Registry::ignore_env_of`]).
    ignored_env: Vec<String>,
    /// The exact env names that are no key and that the section check does not refuse (see [`Registry::allow_env_name`]).
    allowed_env: Vec<&'static str>,
}

impl Registry {
    /// Builds the registry of `keys`.
    ///
    /// # Errors
    ///
    /// A `ConfigError` that names the keys, when a key has a wrong form or fewer than two parts, a key is given twice,
    /// a key is the prefix of another key, two keys have one env name, or the env prefix of a section is the start of
    /// the env prefix of another section.
    pub fn new(keys: impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError> {
        let mut registry = Registry {
            keys: BTreeMap::new(),
            by_env: BTreeMap::new(),
            packages: BTreeSet::new(),
            section_prefixes: Vec::new(),
            families: Vec::new(),
            ignored_env: Vec::new(),
            allowed_env: Vec::new(),
        };
        let mut sections: BTreeMap<String, &'static str> = BTreeMap::new();
        for spec in keys {
            check_form(spec.key)?;
            if registry.keys.contains_key(spec.key) {
                return Err(refuse(format!("the key {} is given two times", spec.key)));
            }
            if let Some(other) = registry.keys.keys().find(|other| is_below(spec.key, other) || is_below(other, spec.key)) {
                let (inner, outer) = if is_below(spec.key, other) { (spec.key, other.as_str()) } else { (other.as_str(), spec.key) };
                return Err(refuse(format!("the key {inner} is below the key {outer}, which holds a value")));
            }
            let env = Registry::env_name(spec.key);
            if env.starts_with("FERROBASE_PKG_") {
                return Err(refuse(format!("the key {} is in the section pkg, which is for the keys of packages", spec.key)));
            }
            if let Some(other) = registry.by_env.get(&env) {
                return Err(refuse(format!("the keys {other} and {} have one env name, {env}", spec.key)));
            }
            registry.by_env.insert(env, spec.key.to_string());
            let section = spec.key.split('.').next().unwrap_or(spec.key);
            sections.entry(format!("{}_", Registry::env_name(section))).or_insert(section);
            registry.keys.insert(spec.key.to_string(), Entry { place: spec.place, repeat: spec.repeat, package: None, level: spec.level });
        }
        for (prefix, section) in &sections {
            if let Some((_, other)) =
                sections.iter().find(|(other_prefix, _)| *other_prefix != prefix && other_prefix.starts_with(prefix.as_str()))
            {
                return Err(refuse(format!(
                    "the env prefix {prefix} of the section {section} is the start of the env prefix of the section {other}"
                )));
            }
        }
        registry.section_prefixes = sections.into_keys().collect();
        Ok(registry)
    }

    /// Allows the env names `<prefix>…<suffix>`: they are not keys, and an unknown one is not an error.
    pub fn allow_env_family(&mut self, prefix: &'static str, suffix: &'static str) {
        self.families.push(Family { prefix, suffix });
    }

    /// Allows the one env name `name`: it is not a key, and the section check does not refuse it (1e-6 ruling 3).
    pub fn allow_env_name(&mut self, name: &'static str) {
        self.allowed_env.push(name);
    }

    /// True when `name` was allowed by `allow_env_name`.
    #[must_use]
    pub fn is_allowed_env_name(&self, name: &str) -> bool {
        self.allowed_env.contains(&name)
    }

    /// Marks the env names of `keys` as known and unused: a command that does not read a key (`dev` and the keys of
    /// `serve`) does not stop for its env name. A name of a section that is no key at all still stops.
    pub fn ignore_env_of(&mut self, keys: impl IntoIterator<Item = &'static str>) {
        self.ignored_env.extend(keys.into_iter().map(Registry::env_name));
    }

    /// True when `name` is the env name of a key that the command does not read.
    #[must_use]
    pub fn is_ignored_env_name(&self, name: &str) -> bool {
        self.ignored_env.iter().any(|ignored| ignored == name)
    }

    /// The env name of a key: `FERROBASE_`, then each part in capitals with `_` between, and `_` before each capital
    /// of a camel-case part (`auth.passwordMinLength` is `FERROBASE_AUTH_PASSWORD_MIN_LENGTH`).
    #[must_use]
    pub fn env_name(key: &str) -> String {
        let words: Vec<String> = key.split('.').flat_map(words).map(|word| word.to_ascii_uppercase()).collect();
        format!("FERROBASE_{}", words.join("_"))
    }

    /// Adds the keys of `package` as `pkg.<package>.<key>`. A key is 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`,
    /// at most 48 bytes (ruling 2 of plan mail-2).
    ///
    /// # Errors
    /// A key of a bad form, a key given two times, a key below another key, two keys with one env name, or a package
    /// added two times. The registry is unchanged after an error.
    pub fn add_package_keys(&mut self, package: &str, keys: &[PackageKey]) -> Result<(), ConfigError> {
        if !is_package_text(package) {
            return Err(refuse(format!(
                "the package name {} is not a lower-case letter and then lower-case letters or digits",
                shown_key(package)
            )));
        }
        if self.packages.contains(package) {
            return Err(refuse(format!("the keys of the package {package} are added two times")));
        }
        let mut added: BTreeMap<String, (String, bool)> = BTreeMap::new();
        for key in keys {
            let full = format!("pkg.{package}.{}", key.key);
            if !is_package_key(&key.key) {
                return Err(refuse(format!(
                    "the key {} of the package {package} is not 1 to {MAX_PACKAGE_KEY_PARTS} parts of a lower-case letter and \
                     then letters or digits, joined by \".\", at most {MAX_PACKAGE_KEY_BYTES} bytes",
                    shown_key(&key.key)
                )));
            }
            let env = Registry::env_name(&full);
            if let Some((other, _)) = added.get(&env) {
                if *other == full {
                    return Err(refuse(format!("the key {full} is given two times")));
                }
                return Err(refuse(format!("the keys {other} and {full} have one env name, {env}")));
            }
            if let Some((other, _)) = added.values().find(|(other, _)| is_below(&full, other) || is_below(other, &full)) {
                let (inner, outer) = if is_below(&full, other) { (full.as_str(), other.as_str()) } else { (other.as_str(), full.as_str()) };
                return Err(refuse(format!("the key {inner} is below the key {outer}, which holds a value")));
            }
            if let Some(other) = self.by_env.get(&env) {
                return Err(refuse(format!("the keys {other} and {full} have one env name, {env}")));
            }
            added.insert(env, (full, key.secret));
        }
        for (env, (full, secret)) in added {
            let place = if secret { Place::Secret } else { Place::Start };
            self.keys.insert(full.clone(), Entry { place, repeat: false, package: Some(package.to_string()), level: Level::Org });
            self.by_env.insert(env, full);
        }
        self.packages.insert(package.to_string());
        Ok(())
    }

    /// The packages whose keys were added, by name.
    pub fn package_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.packages.iter().map(String::as_str)
    }

    /// The spec of `key`.
    #[must_use]
    pub fn spec(&self, key: &str) -> Option<KeyInfo<'_>> {
        self.keys.get_key_value(key).map(|(key, entry)| info(key, entry))
    }

    /// The spec of the key whose env name is `name`.
    #[must_use]
    pub fn by_env_name(&self, name: &str) -> Option<KeyInfo<'_>> {
        self.by_env.get(name).and_then(|key| self.spec(key))
    }

    /// True when `name` starts with the env prefix of a section: a name of this form that is not a key is a mistake.
    #[must_use]
    pub fn is_section_env_name(&self, name: &str) -> bool {
        self.section_prefixes.iter().any(|prefix| name.starts_with(prefix.as_str()))
    }

    /// True when `name` is in an env family.
    #[must_use]
    pub fn is_family_env_name(&self, name: &str) -> bool {
        self.families.iter().any(|family| {
            name.len() > family.prefix.len() + family.suffix.len() && name.starts_with(family.prefix) && name.ends_with(family.suffix)
        })
    }

    /// Each key, in key order.
    pub fn keys(&self) -> impl Iterator<Item = KeyInfo<'_>> + '_ {
        self.keys.iter().map(|(key, entry)| info(key, entry))
    }

    /// Each secret key, in key order.
    pub fn secret_keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.keys().filter(|spec| spec.place == Place::Secret).map(|spec| spec.key)
    }

    /// Each secret key that holds a list of items (`repeat`), in key order: a stored item is one `set` call, and the env
    /// gives all of them as one value split on `,`.
    pub fn repeat_secret_keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.keys().filter(|spec| spec.place == Place::Secret && spec.repeat).map(|spec| spec.key)
    }
}

fn info<'a>(key: &'a str, entry: &'a Entry) -> KeyInfo<'a> {
    KeyInfo { key, place: entry.place, repeat: entry.repeat, package: entry.package.as_deref(), level: entry.level }
}

/// The error of a refused registry.
fn refuse(message: String) -> ConfigError {
    ConfigError { message }
}

/// True when `inner` is a key below `outer` (`a.b.c` is below `a.b`).
pub(crate) fn is_below(inner: &str, outer: &str) -> bool {
    inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with('.'))
}

/// True when each part of `key` is `[a-z][A-Za-z0-9]*`. A text of another form is not printed in a message: it can be
/// a secret that was typed in the place of a key.
pub(crate) fn is_key_text(key: &str) -> bool {
    key.split('.').all(|part| {
        let mut chars = part.chars();
        chars.next().is_some_and(|first| first.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_alphanumeric())
    })
}

/// The text of a key for a message: a text that is not of the key form can be a secret, so it is not printed.
#[must_use]
pub fn shown_key(key: &str) -> &str {
    if is_key_text(key) { key } else { "<a name that is not of the form of a key>" }
}

/// The most parts of the short key of a package (ruling 2 of plan mail-2).
const MAX_PACKAGE_KEY_PARTS: usize = 3;
/// The most bytes of the short key of a package.
const MAX_PACKAGE_KEY_BYTES: usize = 48;

/// True when `key` is 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes: the short key of a package.
/// The same form is in `is_setting_key` of `ferrobase-packages` (the manifest) and in `hidden_when_of` of
/// `ferrobase-build` (help): neither crate depends on this one, so a change of the form changes all three.
fn is_package_key(key: &str) -> bool {
    key.len() <= MAX_PACKAGE_KEY_BYTES && key.split('.').count() <= MAX_PACKAGE_KEY_PARTS && is_key_text(key)
}

/// True when `text` is `[a-z][a-z0-9]*`: the form of a package name (no underscore, so an env name gives one package).
fn is_package_text(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'))
}

/// A key has two parts at least, and each part is `[a-z][A-Za-z0-9]*`.
fn check_form(key: &str) -> Result<(), ConfigError> {
    if key.split('.').count() < 2 {
        return Err(refuse(format!("the key {key} has one part: a key has two parts at least")));
    }
    if !is_key_text(key) {
        return Err(refuse(format!("the key {key} has a part that is not a lower-case letter and then letters or digits")));
    }
    Ok(())
}

/// The words of a camel-case part: a capital starts a word, and a unit such as `KiB` is one word.
fn words(part: &str) -> Vec<String> {
    const UNITS: [&str; 1] = ["KiB"];
    let mut words = Vec::new();
    let mut current = String::new();
    let mut rest = part;
    while let Some(c) = rest.chars().next() {
        if c.is_ascii_uppercase() {
            if let Some(unit) = UNITS.iter().find(|unit| rest.starts_with(**unit)) {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
                words.push((*unit).to_string());
                rest = &rest[unit.len()..];
                continue;
            }
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// The keys of the test section `probe`: one of each place, and one list.
#[cfg(feature = "test-support")]
#[must_use]
pub fn test_keys() -> Vec<KeySpec> {
    vec![
        KeySpec { key: "probe.number", place: Place::Start, repeat: false, level: Level::Org },
        KeySpec { key: "probe.list", place: Place::Start, repeat: true, level: Level::Org },
        KeySpec { key: "probe.host", place: Place::Deployment, repeat: false, level: Level::Org },
        KeySpec { key: "probe.secret", place: Place::Secret, repeat: false, level: Level::Org },
    ]
}
