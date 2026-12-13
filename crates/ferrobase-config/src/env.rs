//! The `FERROBASE_` values of the process environment and of the `.env` file.

use std::{collections::BTreeMap, fmt};

use zeroize::Zeroizing;

/// Where a value of the environment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvSource {
    /// The environment of the process.
    Process,
    /// The `.env` file.
    File,
}

/// The `FERROBASE_` values of the process environment and of the `.env` file. The process environment wins. The value
/// texts are erased when the value is dropped.
#[derive(Clone, Default)]
pub struct EnvValues {
    process: BTreeMap<String, Zeroizing<String>>,
    file: BTreeMap<String, Zeroizing<String>>,
}

impl EnvValues {
    /// Keeps the names that start with `FERROBASE_` of each map.
    #[must_use]
    pub fn new(process: BTreeMap<String, String>, file: BTreeMap<String, String>) -> EnvValues {
        let ours = |map: BTreeMap<String, String>| {
            map.into_iter().filter(|(name, _)| name.starts_with("FERROBASE_")).map(|(name, value)| (name, Zeroizing::new(value))).collect()
        };
        EnvValues { process: ours(process), file: ours(file) }
    }

    /// The value of `name` and its source: the process environment first, then the `.env` file.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<(&str, EnvSource)> {
        self.process
            .get(name)
            .map(|value| (value.as_str(), EnvSource::Process))
            .or_else(|| self.file.get(name).map(|value| (value.as_str(), EnvSource::File)))
    }

    /// Each name with its source: the names of the process environment, then those of the `.env` file.
    pub fn names(&self) -> impl Iterator<Item = (&str, EnvSource)> {
        self.process
            .keys()
            .map(|name| (name.as_str(), EnvSource::Process))
            .chain(self.file.keys().map(|name| (name.as_str(), EnvSource::File)))
    }
}

/// The names only: a value can be a secret.
impl fmt::Debug for EnvValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvValues").field("process", &self.process.keys()).field("file", &self.file.keys()).finish()
    }
}
