//! The build identity of an app: the commit and build time of the app, the version and commit of each package of the
//! built set, and the version of the server binary. The build computes it once per load of the app; the client module
//! `ferrobase:packages`, the server module `ferrobase:server` and `build.json` all hold the same value.
use std::collections::BTreeMap;

/// The identity of one build (JSON form: `{"app": {"builtAt", "commit"}, "packages": {...}, "server": {"version"}}`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildIdentity {
    /// The app.
    pub app: AppBuild,
    /// Each package of the built set, by name.
    pub packages: BTreeMap<String, PackageBuild>,
    /// The server binary.
    pub server: ServerBuild,
}

/// The app of a [`BuildIdentity`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppBuild {
    /// `SOURCE_DATE_EPOCH` in milliseconds since the epoch; never the wall clock.
    pub built_at: Option<u64>,
    /// The commit of the app: 40 or 64 lower-case hex characters.
    pub commit: Option<String>,
}

/// One package of a [`BuildIdentity`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackageBuild {
    /// The commit of the package: 40 or 64 lower-case hex characters.
    pub commit: Option<String>,
    /// The version of the package in the built set.
    pub version: String,
}

/// The server binary of a [`BuildIdentity`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerBuild {
    /// The version of the binary.
    pub version: String,
}

impl BuildIdentity {
    /// The identity with no known value: no commit, no build time, no packages, and the version of this crate (the
    /// workspace has one version). A build with no caller value stays deterministic.
    #[must_use]
    pub fn unknown() -> BuildIdentity {
        BuildIdentity {
            app: AppBuild { built_at: None, commit: None },
            packages: BTreeMap::new(),
            server: ServerBuild { version: env!("CARGO_PKG_VERSION").to_string() },
        }
    }

    /// The JSON text of the identity.
    #[must_use]
    pub fn to_json(&self) -> String {
        // A struct of strings and numbers always serializes; the fallback only keeps the function free of a panic.
        serde_json::to_string(self).unwrap_or_else(|_| unknown_json())
    }
}

/// The JSON text of [`BuildIdentity::unknown`], written by hand: the fallback of [`BuildIdentity::to_json`].
fn unknown_json() -> String {
    format!(r#"{{"app":{{"builtAt":null,"commit":null}},"packages":{{}},"server":{{"version":"{}"}}}}"#, env!("CARGO_PKG_VERSION"))
}

impl Default for BuildIdentity {
    fn default() -> Self {
        BuildIdentity::unknown()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hand-written fallback text of `to_json`, and `to_json` itself, stay the JSON of `unknown()`.
    #[test]
    fn the_json_of_unknown_is_its_serde_value() {
        let unknown = BuildIdentity::unknown();
        let want = serde_json::to_value(&unknown).unwrap();
        for text in [unknown_json(), unknown.to_json()] {
            let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed, want, "{text}");
        }
    }
}
