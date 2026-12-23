//! The `FERROBASE_` values of the process environment and of the `.env` file. An org of a shard has the env file of its
//! supervisor in the place of the process environment (plan 9-1, ruling 7).

use std::{collections::BTreeMap, fmt};

use zeroize::Zeroizing;

/// Where a value of the environment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnvSource {
    /// The environment of the process.
    #[default]
    Process,
    /// The env file that the supervisor gives to an org of a shard. It is in the place of the process environment: an
    /// org never reads the environment of the process.
    Supervisor,
    /// The `.env` file.
    File,
}

/// The `FERROBASE_` values of the process environment (or of the env file of the supervisor) and of the `.env` file.
/// The first one wins. The value texts are erased when the value is dropped.
#[derive(Clone, Default)]
pub struct EnvValues {
    process: BTreeMap<String, Zeroizing<String>>,
    /// The source of the values of `process`: [`EnvSource::Process`] or [`EnvSource::Supervisor`].
    first: EnvSource,
    file: BTreeMap<String, Zeroizing<String>>,
}

impl EnvValues {
    /// Keeps the names that start with `FERROBASE_` of each map.
    #[must_use]
    pub fn new(process: BTreeMap<String, String>, file: BTreeMap<String, String>) -> EnvValues {
        EnvValues { process: ours(process), first: EnvSource::Process, file: ours(file) }
    }

    /// The values of an org of a shard: the env file of the supervisor in the place of the process environment, then
    /// the `.env` file of the org. Keeps the names that start with `FERROBASE_` of each map.
    #[must_use]
    pub fn supervised(supervisor: BTreeMap<String, String>, file: BTreeMap<String, String>) -> EnvValues {
        EnvValues { process: ours(supervisor), first: EnvSource::Supervisor, file: ours(file) }
    }

    /// The value of `name` and its source: the process environment (or the env file of the supervisor) first, then the
    /// `.env` file.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<(&str, EnvSource)> {
        self.process
            .get(name)
            .map(|value| (value.as_str(), self.first))
            .or_else(|| self.file.get(name).map(|value| (value.as_str(), EnvSource::File)))
    }

    /// Each name with its source: the names of the process environment (or of the env file of the supervisor), then
    /// those of the `.env` file.
    pub fn names(&self) -> impl Iterator<Item = (&str, EnvSource)> {
        self.process.keys().map(|name| (name.as_str(), self.first)).chain(self.file.keys().map(|name| (name.as_str(), EnvSource::File)))
    }
}

/// The value of a `NAME=value` line of an env file as the core reads it: the text with one pair of matching quotes
/// (`"` or `'`) removed. The env file reader of the core and the redaction of the router both use it, so that both see
/// the same value.
#[must_use]
pub fn unquoted_env_value(value: &str) -> &str {
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// The entries of `map` whose names start with `FERROBASE_`.
fn ours(map: BTreeMap<String, String>) -> BTreeMap<String, Zeroizing<String>> {
    map.into_iter().filter(|(name, _)| name.starts_with("FERROBASE_")).map(|(name, value)| (name, Zeroizing::new(value))).collect()
}

/// The names only: a value can be a secret.
impl fmt::Debug for EnvValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvValues")
            .field("process", &self.process.keys())
            .field("first", &self.first)
            .field("file", &self.file.keys())
            .finish()
    }
}
