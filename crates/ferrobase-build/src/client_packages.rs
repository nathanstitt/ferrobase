//! The client parts of the packages of a build: what the route scan, the module `ferrobase:packages` and the native
//! check read (plan 4e, ruling 2). The caller reads the manifests and gives the values to the build's
//! [`crate::CompileWatch`]; the build crate reads no manifest.
use std::{collections::BTreeMap, path::PathBuf};

/// One navigation entry of a package (spec 5.2 `client.nav`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientNav {
    /// The text of the entry.
    pub label: String,
    /// The icon name.
    pub icon: String,
    /// The place in the navigation.
    pub order: i64,
}

/// One settings screen of a package (spec 5.2 `client.settings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSettings {
    /// The id, unique in the package.
    pub id: String,
    /// The text of the screen.
    pub label: String,
    /// The component path, relative to the package directory.
    pub component: String,
}

/// The client parts of one package of the set, as the caller read them (ruling 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientPackage {
    /// The package name.
    pub name: String,
    /// The version text.
    pub version: String,
    /// The directory of the client files, as a link path, never canonical (ruling 38): `<app>/packages/<name>` for a JS
    /// package (also when it is a link), `<app>/node_modules/<npm>` for the companion of a Rust package.
    pub dir: PathBuf,
    /// The npm name of a Rust package's companion that is not installed (ruling 39); `None` for a JS package and for an
    /// installed companion. Each client build stops with `rust_client_missing` when one is `Some`.
    pub companion_missing: Option<String>,
    /// `client.routes`, relative to `dir`.
    pub routes: Option<String>,
    /// `client.nav`.
    pub nav: Option<ClientNav>,
    /// `client.settings`, in manifest order.
    pub settings: Vec<ClientSettings>,
    /// `client.help`, relative to `dir`.
    pub help: Option<String>,
    /// The native modules of the package.
    pub native_modules: Vec<String>,
    /// The manifest `schema`, relative to `dir`: a required peer may import its file graph (ruling 7). `None` for a Rust
    /// package (its schema is an npm package, spec 12.3).
    pub schema: Option<String>,
    /// The required peers, sorted.
    pub required_peers: Vec<String>,
    /// The help tokens of the package: token name to the full setting key `pkg.<name>.<key>` (ruling 23).
    pub help_tokens: BTreeMap<String, String>,
    /// The full keys `pkg.<name>.<key>` of the `bool` settings of the package: the names that a `hiddenWhen` may use
    /// (ruling 29).
    pub config_bools: Vec<String>,
}

impl ClientPackage {
    /// Whether the package has a part that `ferrobase:packages` lists (routes, nav, a settings screen or help).
    #[must_use]
    pub fn has_client_parts(&self) -> bool {
        self.routes.is_some() || self.nav.is_some() || !self.settings.is_empty() || self.help.is_some()
    }
}

/// The packages of a build, in name order.
pub type ClientPackages = Vec<ClientPackage>;
