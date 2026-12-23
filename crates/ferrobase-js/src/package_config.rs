//! The settings and secrets of the packages, as the binary gives them to the pool (plan 4b, ruling 15).

use std::collections::BTreeMap;

use ferrobase_data::PackageName;
use zeroize::Zeroizing;

/// The resolved settings of each package (ruling 15): for each package, each declared key with its value or `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PackageConfig {
    packages: BTreeMap<PackageName, BTreeMap<String, Option<serde_json::Value>>>,
}

impl PackageConfig {
    /// The settings of `packages`.
    #[must_use]
    pub fn new(packages: BTreeMap<PackageName, BTreeMap<String, Option<serde_json::Value>>>) -> PackageConfig {
        PackageConfig { packages }
    }

    /// `None`: `key` is not a key of `package`; `Some(None)`: declared, no value.
    #[must_use]
    pub fn get(&self, package: &PackageName, key: &str) -> Option<Option<&serde_json::Value>> {
        self.packages.get(package)?.get(key).map(Option::as_ref)
    }

    /// The JSON text of the settings: `{package: {key: value or null}}`. Both maps are sorted and each value is a scalar, so
    /// the same settings always give the same text (the snapshot key of a seed hashes it). This type does not check that
    /// each value is a scalar: the caller that makes it does. `package_settings` of the `ferrobase` crate (`value_of`)
    /// parses each value by its declared type (`string`, `int`, `bool`, `duration`), and the manifest check gives each
    /// default that type. It holds no secret: the secrets
    /// are not in the settings.
    ///
    /// # Errors
    /// The error of `serde_json`.
    pub fn canonical_json(&self) -> serde_json::Result<String> {
        let named: BTreeMap<&str, &BTreeMap<String, Option<serde_json::Value>>> =
            self.packages.iter().map(|(package, values)| (package.as_str(), values)).collect();
        serde_json::to_string(&named)
    }
}

/// Why a secret of a package was not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackageSecretError {
    /// `secret_unknown_key`: the package does not declare the key.
    #[error("secret_unknown_key: the package {package} declares no secret {key}")]
    Unknown {
        /// The package.
        package: String,
        /// The short key.
        key: String,
    },
    /// `secret_unavailable`: the store cannot be read (the text has no value).
    #[error("secret_unavailable: {0}")]
    Unavailable(String),
}

/// The secrets of the packages, as the binary gives them (ruling 15).
pub trait PackageSecrets: Send + Sync {
    /// The secret `pkg.<package>.<key>`, read at each call.
    ///
    /// # Errors
    /// `PackageSecretError`.
    fn get(&self, package: &PackageName, key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError>;
}
