//! The client parts of the packages of a build: what the route scan, the module `ferrobase:packages` and the native
//! check read (plan 4e, ruling 2). The caller reads the manifests and gives the values to the build's
//! [`crate::CompileWatch`]; the build crate reads no manifest.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::{
    error::{BuildError, CrossPackageImport, io},
    sources::{Refusal, check_package_file, display, in_installed_package, in_package_source, path_from},
};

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

/// The packages of a client build by canonical directory, and the canonical schema file graph of each.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClientOwners {
    app: PathBuf,
    /// (name, canonical dir, required peers), in name order.
    packages: Vec<(String, PathBuf, Vec<String>)>,
    /// The canonical files of the schema graph of each package that has a schema, by name.
    schema_graphs: BTreeMap<String, BTreeSet<PathBuf>>,
}

/// What the build calls a file of the app outside the packages in the error of a refused import.
const THE_APP: &str = "the app";

/// Why the read rule of the client code refuses an import of a file of a package.
#[derive(Debug)]
pub(crate) enum ClientRefusal {
    /// The target is a file of another package, or of the app: `error` is `BuildError::ClientCrossPackageImport`, and
    /// `key` sorts it among the other refusals of a build (the importer as the error names it, and the import).
    Cross { key: String, error: BuildError },
    /// The target is a file of the package that its own rule refuses (a hidden file): `BuildError::FileRefused`.
    File(Refusal),
}

impl ClientOwners {
    /// The owners of the files below `app` (canonical) for the packages `packages`. A package whose directory does not
    /// exist owns nothing.
    ///
    /// # Errors
    /// `BuildError::Io` for a package directory or a schema file that cannot be read.
    pub(crate) fn new(app: &Path, packages: &[ClientPackage]) -> Result<ClientOwners, BuildError> {
        let mut owners = ClientOwners { app: app.to_path_buf(), ..ClientOwners::default() };
        for package in packages {
            let dir = match package.dir.canonicalize() {
                Ok(dir) => dir,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io("read", &package.dir)(error)),
            };
            if let Some(schema) = &package.schema {
                owners.schema_graphs.insert(package.name.clone(), crate::server_module::schema_graph(&dir, schema)?);
            }
            owners.packages.push((package.name.clone(), dir, package.required_peers.clone()));
        }
        owners.packages.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(owners)
    }

    /// The index of the package whose canonical directory holds `canonical` (the deepest; none under a `node_modules`
    /// below that directory).
    pub(crate) fn owner_of(&self, canonical: &Path) -> Option<usize> {
        self.packages
            .iter()
            .enumerate()
            .filter(|(_, (_, dir, _))| in_package_source(dir, canonical))
            .max_by_key(|(_, (_, dir, _))| dir.components().count())
            .map(|(index, _)| index)
    }

    /// The index of the package `name`, when its directory exists.
    pub(crate) fn index_of(&self, name: &str) -> Option<usize> {
        self.packages.iter().position(|(known, _, _)| known == name)
    }

    /// The name of the package at `index`.
    pub(crate) fn name_at(&self, index: usize) -> &str {
        self.packages.get(index).map_or("", |(name, _, _)| name.as_str())
    }

    /// Ruling 7: whether the file `importer` (canonical) of package `from` may read `canonical`, which `specifier`
    /// named. `Ok` for its own files, npm files and the schema graph of a required peer.
    ///
    /// # Errors
    /// `BuildError::ClientCrossPackageImport` for a file of another package, or a file of the app outside the packages.
    pub(crate) fn may_read(&self, from: usize, importer: &Path, specifier: &str, canonical: &Path) -> Result<(), BuildError> {
        // The owner of the target comes first (ruling 33): a file of another package is refused however the import
        // reaches it, by a path or by the name of a package that the app links in `node_modules`.
        let other = match self.owner_of(canonical) {
            Some(to) if to == from => return Ok(()),
            Some(to) => {
                let (name, _, _) = &self.packages[to];
                let required = self.packages[from].2.contains(name);
                if required && self.schema_graphs.get(name).is_some_and(|graph| graph.contains(canonical)) {
                    return Ok(());
                }
                name.clone()
            }
            None if self.in_app(canonical) => THE_APP.to_string(),
            // A file of an installed npm package: the read rule of the app judges it.
            None if in_installed_package(&self.app, canonical) => return Ok(()),
            // Any other file (a file of the workspace around a linked package, a hidden directory) is no file that a
            // package may read: the app's rule would take it for a file of the package's own root.
            None => {
                return Err(BuildError::FileRefused {
                    importer: self.label(from, importer),
                    import: self.import_text(specifier),
                    path: display(&self.app, canonical),
                    reason: "is outside the package; a client file of a package may import its own files, npm modules and the schema of a required peer"
                        .to_string(),
                });
            }
        };
        let import = self.import_text(specifier);
        Err(BuildError::ClientCrossPackageImport(Box::new(CrossPackageImport {
            importer: self.label(from, importer),
            import,
            package: self.packages[from].0.clone(),
            other,
        })))
    }

    /// The name of `file` in an error when it is a file of a package that lives outside the app: `packages/<name>/<path>`,
    /// so that the error has no path of this machine. `None` for any other file.
    pub(crate) fn name_outside_app(&self, file: &Path) -> Option<String> {
        let canonical = file.canonicalize().ok()?;
        let index = self.owner_of(&canonical).filter(|_| !self.in_app(&canonical))?;
        Some(self.label(index, &canonical))
    }

    /// The import as an error shows it: no absolute path of this machine.
    fn import_text(&self, specifier: &str) -> String {
        if Path::new(specifier).is_absolute() { path_from(&self.app, Path::new(specifier)) } else { specifier.to_string() }
    }

    /// Whether `id` is a file of a package (not under a `node_modules` below the package).
    pub(crate) fn owns(&self, id: &str) -> bool {
        self.owner_of(Path::new(crate::web::split_query(id).0)).is_some()
    }

    /// Whether `canonical` is a file of the app with no `node_modules` part below the app.
    fn in_app(&self, canonical: &Path) -> bool {
        in_package_source(&self.app, canonical)
    }

    /// The judgement of an import of `specifier` in the file `importer` that resolved to `resolved` (module ids, with
    /// an optional query). `Ok(None)`: the importer is no file of a package, or the target is an npm file or does not
    /// exist, and the read rule of the app judges the import. `Ok(Some(file))`: the importer is a file of a package, and
    /// the target `file` (canonical) is one that it may read, with the rule of a file of a package for a hidden file.
    ///
    /// # Errors
    /// [`ClientRefusal`].
    pub(crate) fn judge(&self, importer: &str, specifier: &str, resolved: &str) -> Result<Option<PathBuf>, ClientRefusal> {
        let Ok(importer) = Path::new(crate::web::split_query(importer).0).canonicalize() else { return Ok(None) };
        let Ok(target) = Path::new(crate::web::split_query(resolved).0).canonicalize() else { return Ok(None) };
        let Some(from) = self.owner_of(&importer) else {
            // The shell may import any file of the app, and the files of a package are the app's, also when the app links
            // the package from outside it (ruling 7).
            let Some(to) = self.owner_of(&target).filter(|_| self.in_app(&importer)) else { return Ok(None) };
            return check_package_file(&self.app, &self.packages[to].1, &target).map(Some).map_err(ClientRefusal::File);
        };
        self.may_read(from, &importer, specifier, &target).map_err(|error| match error {
            BuildError::FileRefused { path, reason, .. } => ClientRefusal::File(Refusal { path, reason }),
            error => ClientRefusal::Cross { key: format!("{}\0{specifier}", self.label(from, &importer)), error },
        })?;
        let Some(to) = self.owner_of(&target) else { return Ok(None) };
        check_package_file(&self.app, &self.packages[to].1, &target).map(Some).map_err(ClientRefusal::File)
    }

    /// Whether `id` is app code: under the app (no `node_modules` part) or under a package directory (no `node_modules`
    /// part below it).
    pub(crate) fn is_client_code(&self, id: &str) -> bool {
        let path = Path::new(crate::web::split_query(id).0);
        path.strip_prefix(&self.app).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules"))
            || self.owner_of(path).is_some()
    }

    /// The name of the file `canonical` of package `index` in an error: `packages/<name>/<path>`, whatever the place of
    /// the package is on this machine.
    pub(crate) fn label(&self, index: usize, canonical: &Path) -> String {
        let (name, dir, _) = &self.packages[index];
        let rest = canonical.strip_prefix(dir).unwrap_or(canonical);
        format!("packages/{name}/{}", rest.to_string_lossy().replace('\\', "/"))
    }
}
