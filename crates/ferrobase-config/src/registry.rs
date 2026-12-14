//! The registry of the keys of a deployment: which keys exist, where each may be set, and the env name of each.

use std::collections::BTreeMap;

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

/// One key of the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    /// The dotted name, such as `serverCode.writeRuntimes`.
    pub key: &'static str,
    /// Where the key may be set.
    pub place: Place,
    /// True when the key holds a list that the flag or the env gives one item at a time.
    pub repeat: bool,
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
    keys: BTreeMap<&'static str, KeySpec>,
    by_env: BTreeMap<String, &'static str>,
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
                let (inner, outer) = if is_below(spec.key, other) { (spec.key, *other) } else { (*other, spec.key) };
                return Err(refuse(format!("the key {inner} is below the key {outer}, which holds a value")));
            }
            let env = Registry::env_name(spec.key);
            if let Some(other) = registry.by_env.get(&env) {
                return Err(refuse(format!("the keys {other} and {} have one env name, {env}", spec.key)));
            }
            registry.by_env.insert(env, spec.key);
            let section = spec.key.split('.').next().unwrap_or(spec.key);
            sections.entry(format!("{}_", Registry::env_name(section))).or_insert(section);
            registry.keys.insert(spec.key, spec);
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

    /// The spec of `key`.
    #[must_use]
    pub fn spec(&self, key: &str) -> Option<KeySpec> {
        self.keys.get(key).copied()
    }

    /// The spec of the key whose env name is `name`.
    #[must_use]
    pub fn by_env_name(&self, name: &str) -> Option<KeySpec> {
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
    pub fn keys(&self) -> impl Iterator<Item = KeySpec> + '_ {
        self.keys.values().copied()
    }

    /// Each secret key, in key order.
    pub fn secret_keys(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.keys().filter(|spec| spec.place == Place::Secret).map(|spec| spec.key)
    }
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
        KeySpec { key: "probe.number", place: Place::Start, repeat: false },
        KeySpec { key: "probe.list", place: Place::Start, repeat: true },
        KeySpec { key: "probe.host", place: Place::Deployment, repeat: false },
        KeySpec { key: "probe.secret", place: Place::Secret, repeat: false },
    ]
}
