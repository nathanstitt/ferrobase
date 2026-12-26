//! The client parts of the packages of a build: what the route scan, the module `ferrobase:packages` and the native
//! check read (plan 4e, ruling 2). The caller reads the manifests and gives the values to the build's
//! [`crate::CompileWatch`]; the build crate reads no manifest.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::{
    error::{BuildError, CrossPackageImport, NativeModuleReason, PackageImportFacts, io},
    package_imports::{
        Importer, Judged, PackageImports, Side,
        optional::{self, MemberUse, OptionalJudge},
    },
    sources::{
        Refusal, check_package_file, display, in_installed_package, in_package_source, node_package_link, node_package_root, normalize,
        path_from,
    },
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

/// One entry that a package gives to a slot (spec 14.5 `client.slots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSlotEntry {
    /// The slot, `<definer>.<name>`.
    pub slot: String,
    /// The module path, relative to the package directory.
    pub module: String,
    /// The place in the slot.
    pub order: i64,
}

/// The client parts of one package of the set, as the caller read them (ruling 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientPackage {
    /// The package name.
    pub name: String,
    /// The version text.
    pub version: String,
    /// The directory of the client files, as a link path, never canonical (ruling 38): `<app>/packages/<name>` for a JS
    /// package (also when it is a link); for the companion of a Rust package, `<dir>/node_modules/<npm>` where Node's
    /// lookup from the app finds it (the app or a directory above it, as a hoisted workspace has it).
    pub dir: PathBuf,
    /// The npm name of the companion when the package is a Rust package (ruling 3); `None` for a JS package.
    pub companion: Option<String>,
    /// The npm name of a Rust package's companion that is not installed (ruling 39); `None` for a JS package and for an
    /// installed companion. Each client build stops with `rust_client_missing` when one is `Some`.
    pub companion_missing: Option<String>,
    /// `client.routes`, relative to `dir`.
    pub routes: Option<String>,
    /// `client.publicRoutes`, relative to `dir`: the pages that open with no session.
    pub public_routes: Option<String>,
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
    /// The optional peers, sorted.
    pub optional_peers: Vec<String>,
    /// The optional peers that are not installed, sorted: the entries to their slots are left out (spec 14.5). An entry
    /// to any other definer that is not in the set stops the build with `slot_unknown`.
    pub absent_optional_peers: Vec<String>,
    /// The slots that the package declares (`client.slotTypes`): the type of each, `<path>#<Type>`, by slot name.
    pub slot_types: BTreeMap<String, String>,
    /// The entries that the package gives to slots (`client.slots`), in slot order, then in manifest order.
    pub slots: Vec<ClientSlotEntry>,
    /// The help tokens of the package: token name to the full setting key `pkg.<name>.<key>` (ruling 23).
    pub help_tokens: BTreeMap<String, String>,
    /// The full keys `pkg.<name>.<key>` of the `bool` settings of the package: the names that a `hiddenWhen` may use
    /// (ruling 29).
    pub config_bools: Vec<String>,
}

impl ClientPackage {
    /// Whether the package has a part that `ferrobase:packages` lists (routes, public routes, nav, a settings screen,
    /// help, a slot or a slot entry).
    #[must_use]
    pub fn has_client_parts(&self) -> bool {
        self.routes.is_some()
            || self.public_routes.is_some()
            || self.nav.is_some()
            || !self.settings.is_empty()
            || self.help.is_some()
            || !self.slot_types.is_empty()
            || !self.slots.is_empty()
    }
}

/// The packages of a build, in name order.
pub type ClientPackages = Vec<ClientPackage>;

/// `dir` with its parent made canonical and its last part kept: the link path of a directory that may itself be a link
/// (ruling 38), in the form of the canonical app. `None` when the parent cannot be made canonical.
fn link_form(dir: &Path) -> Option<PathBuf> {
    Some(dir.parent()?.canonicalize().ok()?.join(dir.file_name()?))
}

/// The directory `dir` of a package relative to the app `app`, through its link path (ruling 38); `None` when it is not
/// below the app.
///
/// `app` is canonical (a build makes it so), and the caller made `dir` from the app path as it was given. So a directory
/// that is not below `app` as written is judged again with its parent made canonical: the directory itself may be a link
/// (ruling 38), and its parent may not.
pub(crate) fn dir_under_app(app: &Path, dir: &Path) -> Option<PathBuf> {
    dir.strip_prefix(app).map(Path::to_path_buf).ok().or_else(|| link_form(dir)?.strip_prefix(app).map(Path::to_path_buf).ok())
}

/// The name of the directory `dir` relative to the app `app` through its link path, with `/`: `packages/notes`,
/// `node_modules/@scope/name`, or `../node_modules/@scope/name` for a companion in a directory above the app. It has no
/// path of this machine and no place in a store, whatever `dir`'s form is.
pub(crate) fn dir_label(app: &Path, dir: &Path) -> String {
    let relative = match dir_under_app(app, dir) {
        Some(under) => under.to_string_lossy().into_owned(),
        None => path_from(app, &link_form(dir).unwrap_or_else(|| dir.to_path_buf())),
    };
    relative.replace('\\', "/")
}

/// The name of the directory `dir` of the package `name` in an error, a warning or a dev overlay: [`dir_label`], but
/// `packages/<name>` for a directory that the app reaches by no link (an operator package, final review of 4e, M4). Its
/// path from the app would climb out of the app and spell the directories of this machine. A label that climbs only to
/// a `node_modules` above the app (a hoisted companion) stays.
pub(crate) fn shown_dir_label(app: &Path, dir: &Path, name: &str) -> String {
    let label = dir_label(app, dir);
    if label.starts_with("../") && !label.trim_start_matches("../").starts_with("node_modules/") {
        format!("packages/{name}")
    } else {
        label
    }
}

/// The place of the companion `npm` where Node's lookup from the app directory `dir` finds it: the link path
/// `<dir or a directory above>/node_modules/<npm>`, never the canonical place in a store (rulings 38 and 39). `None` when
/// no `node_modules` has it.
///
/// # Errors
/// `BuildError::Io` (`read`, the file relative to `dir`) for a place that cannot be read (an error other than not-found).
pub fn companion_link(dir: &Path, npm: &str) -> Result<Option<PathBuf>, BuildError> {
    node_package_link(dir, npm).map_err(|(path, source)| io("read", path_from(dir, &path))(source))
}

/// The checks at the start of each client build (web, native, dev web, dev native), before the route scan (ruling 39):
/// a Rust package's companion that is not installed (`rust_client_missing`) or that the lookup cannot read (`io`), then
/// the native modules (ruling 13), then the directory of each companion (`rust_client_dir`) and its `routes` and `help`
/// (`rust_client_path`). Gives the sorted union of the native modules.
///
/// # Errors
/// `BuildError::RustClientMissing`, `BuildError::Io`, the errors of [`native_modules_of`], `BuildError::RustClientDir`,
/// `BuildError::RustClientPath`.
pub(crate) fn check_client_packages(app: &Path, packages: &[ClientPackage]) -> Result<Vec<String>, BuildError> {
    let mut by_name: Vec<&ClientPackage> = packages.iter().collect();
    by_name.sort_by(|a, b| a.name.cmp(&b.name));
    for package in &by_name {
        let missing = |npm: &str| BuildError::RustClientMissing { package: package.name.clone(), npm: npm.to_string() };
        if let Some(npm) = &package.companion_missing {
            return Err(missing(npm));
        }
        // The load of the app made the list; a lookup that cannot read is an error of its own, not "not installed". A
        // companion that the lookup finds in another directory than the load did (the install changed in between) is
        // not built from the old place. The two paths are compared by their real directories: the caller may give the
        // app in another form (`/var` and `/private/var` on macOS).
        if let Some(npm) = &package.companion {
            let Some(found) = companion_link(app, npm)? else { return Err(missing(npm)) };
            let same = found.canonicalize().ok().zip(package.dir.canonicalize().ok()).is_some_and(|(found, given)| found == given);
            if !same {
                return Err(BuildError::RustClientMoved { package: package.name.clone(), npm: npm.clone() });
            }
        }
    }
    let modules = native_modules_of(app, packages)?;
    let canonical: Vec<(&ClientPackage, PathBuf)> =
        by_name.iter().filter_map(|package| Some((*package, package.dir.canonicalize().ok()?))).collect();
    for package in by_name.into_iter().filter(|package| package.companion.is_some()) {
        check_companion_dir(app, package, &canonical)?;
        for (field, path) in [("routes", &package.routes), ("publicRoutes", &package.public_routes), ("help", &package.help)] {
            if path.as_deref().is_some_and(|path| !is_directory_inside(&package.dir, path)) {
                return Err(BuildError::RustClientPath { package: package.name.clone(), field });
            }
        }
    }
    Ok(modules)
}

/// The directory of a companion is one of its own: not the app, not a directory that holds the app, and not the
/// directory of another package or a directory inside it or around it. Else the companion would own the shell's files or
/// another package's, and its files could read them as its own.
fn check_companion_dir(app: &Path, package: &ClientPackage, canonical: &[(&ClientPackage, PathBuf)]) -> Result<(), BuildError> {
    let refused = |other: &str| BuildError::RustClientDir { package: package.name.clone(), other: other.to_string() };
    let Some((_, dir)) = canonical.iter().find(|(known, _)| known.name == package.name) else {
        return Err(io("read", shown_dir_label(app, &package.dir, &package.name))(std::io::Error::from(std::io::ErrorKind::NotFound)));
    };
    if app.starts_with(dir) {
        return Err(refused(THE_APP));
    }
    let overlaps = |other: &Path| dir.starts_with(other) || other.starts_with(dir);
    match canonical.iter().find(|(other, other_dir)| other.name != package.name && overlaps(other_dir)) {
        Some((other, _)) => Err(refused(&other.name)),
        None => Ok(()),
    }
}

/// Whether `path` (a decl path) is a plain relative path to a directory that is inside the canonical directory `dir`,
/// with no part that is hidden or `node_modules` (ruling 31): the walk of the routes and of the help starts there.
fn is_directory_inside(dir: &Path, path: &str) -> bool {
    let plain = !path.is_empty()
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && part != "node_modules");
    let Ok(root) = dir.canonicalize() else { return false };
    plain && dir.join(path).canonicalize().is_ok_and(|real| real.starts_with(&root) && real.is_dir())
}

/// The sorted union of the `native_modules` of `packages`, after the check of ruling 13 against the app's `package.json`.
///
/// # Errors
/// `BuildError::NativeModuleMissing { package, module, reason }` (`native_module_missing`; reason `not_listed` or
/// `not_installed`), the first in (package, module) order; `BuildError::Io` for a `package.json` that cannot be read, and
/// `BuildError::AppPackageJson` (`package_json_invalid`) for one that is not JSON.
pub(crate) fn native_modules_of(app: &Path, packages: &[ClientPackage]) -> Result<Vec<String>, BuildError> {
    let needed: BTreeSet<(&str, &str)> =
        packages.iter().flat_map(|package| package.native_modules.iter().map(|module| (package.name.as_str(), module.as_str()))).collect();
    if needed.is_empty() {
        return Ok(Vec::new());
    }
    let listed = listed_dependencies(app)?;
    for (package, module) in &needed {
        let missing = |reason| BuildError::NativeModuleMissing { package: (*package).to_string(), module: (*module).to_string(), reason };
        if !listed.contains(*module) {
            return Err(missing(NativeModuleReason::NotListed));
        }
        let installed = node_package_root(app, module).map_err(|(path, source)| io("read", path_from(app, &path))(source))?;
        if installed.is_none() {
            return Err(missing(NativeModuleReason::NotInstalled));
        }
    }
    let union: BTreeSet<&str> = needed.iter().map(|(_, module)| *module).collect();
    Ok(union.into_iter().map(str::to_string).collect())
}

/// The names that the `dependencies`, `peerDependencies` and `devDependencies` of the app's `package.json` list (the
/// fields of the fingerprint's candidates).
fn listed_dependencies(app: &Path) -> Result<BTreeSet<String>, BuildError> {
    let file = Path::new("package.json");
    let text = std::fs::read_to_string(app.join(file)).map_err(io("read", file))?;
    let package: serde_json::Value =
        ferrobase_json::from_str(&text).map_err(|error| BuildError::AppPackageJson { reason: error.to_string() })?;
    let names = ["dependencies", "peerDependencies", "devDependencies"]
        .into_iter()
        .filter_map(|field| package.get(field).and_then(serde_json::Value::as_object))
        .flat_map(|deps| deps.keys().cloned());
    Ok(names.collect())
}

/// The packages of a client build by canonical directory, and the canonical schema file graph of each.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClientOwners {
    app: PathBuf,
    /// (name, canonical dir, required peers), in name order.
    packages: Vec<(String, PathBuf, Vec<String>)>,
    /// The canonical files of the schema graph of each package that has a schema, by name.
    schema_graphs: BTreeMap<String, BTreeSet<PathBuf>>,
    /// The name of each package's directory relative to the app ([`dir_label`]), by name.
    labels: BTreeMap<String, String>,
    /// `<app>/<label>` of each package: the form of a module id that the route table gives (a link path, not canonical).
    links: Vec<PathBuf>,
    /// The map of the imports between packages by npm name (spec 14.4), read with the packages at the start of a build.
    imports: PackageImports,
    /// Each link form of [`ClientOwners::links`] with the canonical directory of its package.
    link_dirs: Vec<(PathBuf, PathBuf)>,
}

/// An import by npm name in a client file ([`ClientOwners::by_name`]).
#[derive(Debug)]
pub(crate) struct ByName {
    /// The importer as an error names it.
    pub(crate) label: String,
    /// The query of the import (`url` of `x.png?url`), which the entry file keeps; empty for none.
    pub(crate) query: String,
    /// The judgement of the map.
    pub(crate) judged: Result<Judged, BuildError>,
    /// Whether the entry is a file of the importer's own package (a self-import, ruling 7): its members are not checked,
    /// as the member check is for the entries of peers (spec 14.4.4).
    pub(crate) own: bool,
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
    /// The owners of the files below `app` (canonical) for the packages `packages`, with the map of the imports by npm
    /// name `imports`. A package whose directory does not exist owns nothing.
    ///
    /// # Errors
    /// `BuildError::Io` for a package directory or a schema file that cannot be read.
    pub(crate) fn new(app: &Path, packages: &[ClientPackage], imports: PackageImports) -> Result<ClientOwners, BuildError> {
        let mut owners = ClientOwners { app: app.to_path_buf(), imports, ..ClientOwners::default() };
        for package in packages {
            let label = dir_label(app, &package.dir);
            let shown = shown_dir_label(app, &package.dir, &package.name);
            let dir = match package.dir.canonicalize() {
                Ok(dir) => dir,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io("read", shown.as_str())(error)),
            };
            if let Some(schema) = &package.schema {
                owners.schema_graphs.insert(package.name.clone(), crate::server_module::schema_graph(&dir, schema)?);
            }
            // The link form as the route table writes it (`<app>/../node_modules/<npm>` for a hoisted companion), and the
            // same path lexically normalized: a module id can come in either form.
            let link = app.join(&label);
            let normalized = normalize(&link);
            if normalized != link {
                owners.link_dirs.push((normalized.clone(), dir.clone()));
                owners.links.push(normalized);
            }
            owners.link_dirs.push((link.clone(), dir.clone()));
            owners.links.push(link);
            owners.labels.insert(package.name.clone(), shown);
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

    /// The canonical directory of the package that holds `canonical` ([`ClientOwners::owner_of`]).
    pub(crate) fn dir_of(&self, canonical: &Path) -> Option<PathBuf> {
        self.owner_of(canonical).and_then(|index| self.packages.get(index)).map(|(_, dir, _)| dir.clone())
    }

    /// The canonical paths that `path` names through the link of a package (R5 of plan nb-g40): for `path` at or below a
    /// link, the same place below the package's canonical directory; for `path` above a link, that directory. Lexical
    /// only (the link can be gone, as after its `Delete`). Empty for a path that names no link.
    pub(crate) fn canonical_forms(&self, path: &Path) -> Vec<PathBuf> {
        self.link_dirs
            .iter()
            .filter(|(link, dir)| link != dir)
            .filter_map(|(link, dir)| match path.strip_prefix(link) {
                Ok(rest) => Some(dir.join(rest)),
                Err(_) => link.starts_with(path).then(|| dir.clone()),
            })
            .collect()
    }

    /// The index of the package `name`, when its directory exists.
    pub(crate) fn index_of(&self, name: &str) -> Option<usize> {
        self.packages.iter().position(|(known, _, _)| known == name)
    }

    /// The name of the package at `index`.
    pub(crate) fn name_at(&self, index: usize) -> Option<&str> {
        self.packages.get(index).map(|(name, _, _)| name.as_str())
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
        let path = Path::new(crate::web::split_query(id).0);
        self.owner_of(path).is_some() || self.under_link(path)
    }

    /// Whether `path` is below the link path of a package (not under a `node_modules` below it): a route file of a
    /// companion that the route table names through its link.
    fn under_link(&self, path: &Path) -> bool {
        self.links.iter().any(|link| in_package_source(link, path))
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

    /// The judgement of the import `specifier` of the client file `importer` by the map of the imports by npm name (spec
    /// 14.4.3), before the import resolves. `None`: the import names no package of the map, or the importer is no file
    /// of a package or of the app (a virtual module, an npm file, no script), and it resolves as before (ruling 6).
    ///
    /// The importer's package comes from the map ([`PackageImports::owner_of`]); a file of a package that the map does
    /// not know is refused for an import that the map would judge, never judged as the shell. A query other than
    /// `?optional` (`x.png?url`) is split off before the judgement and kept for the entry file.
    pub(crate) fn by_name(&self, importer: &str, specifier: &str) -> Option<ByName> {
        if importer.starts_with('\0') || !crate::web::is_script(importer) {
            return None;
        }
        let (bare, query) = match specifier.strip_suffix("?optional") {
            Some(_) => (specifier, ""),
            None => crate::web::split_query(specifier),
        };
        // A plain import of a name that no package of the map has is judged by no rule of the map: no read of the disk.
        let npm = crate::sources::package_name(bare)?;
        if !specifier.ends_with("?optional") && !self.imports.names_package(npm) {
            return None;
        }
        let canonical = Path::new(crate::web::split_query(importer).0).canonicalize().ok()?;
        let client_owner = self.owner_of(&canonical);
        let label = client_owner.map_or_else(|| display(&self.app, &canonical), |index| self.label(index, &canonical));
        let importer_package = self.imports.owner_of(&canonical);
        let judged = match importer_package {
            Some(package) => self.imports.judge(Importer::Package { package, label: &label }, bare, Side::Client)?,
            None => match client_owner {
                Some(index) => Err(self.unknown_importer(index, &label, bare)?),
                None if self.in_app(&canonical) => self.imports.judge(Importer::Shell { label: &label }, bare, Side::Client)?,
                None => return None,
            },
        };
        let own = matches!((&judged, importer_package), (Ok(Judged::Entry { package, .. }), Some(me)) if me.package().name == *package);
        Some(ByName { label, query: query.to_string(), judged, own })
    }

    /// The refusal of an import by npm name in a file of the package at `index`, which the map does not know: `None` when
    /// the import names no package of the map (the old rules judge it).
    fn unknown_importer(&self, index: usize, label: &str, specifier: &str) -> Option<BuildError> {
        let (bare, optional) = specifier.strip_suffix("?optional").map_or((specifier, false), |bare| (bare, true));
        let npm = crate::sources::package_name(bare)?;
        let facts = |peer: &str| {
            Box::new(PackageImportFacts {
                importer: label.to_string(),
                import: specifier.to_string(),
                package: self.packages[index].0.clone(),
                peer: peer.to_string(),
            })
        };
        if optional {
            return Some(BuildError::PackageImportUnknown(facts(npm)));
        }
        let peer = self.imports.by_npm(npm)?;
        Some(BuildError::PackageNotAPeer(facts(&peer.name)))
    }

    /// The presence of the package of the `?optional` import `specifier` of the client file `importer`
    /// ([`crate::package_imports::optional::OptionalJudge::presence`]), by [`ClientOwners::by_name`].
    fn optional_presence(&self, importer: &str, specifier: &str) -> Option<Result<bool, BuildError>> {
        let judged = self.by_name(importer, specifier)?.judged;
        Some(judged.map(|judged| matches!(judged, Judged::Entry { .. })))
    }

    /// The label of the client file `id` in an error of the `?optional` step, when the step is for it: a script of the
    /// app or of a package (no npm file, no virtual module) whose text `code` may need the step.
    fn optional_label(&self, id: &str, code: &str) -> Option<String> {
        if id.starts_with('\0') || !self.is_client_code(id) || !self.imports.wants_optional_step(code, Side::Client) {
            return None;
        }
        let canonical = Path::new(crate::web::split_query(id).0).canonicalize().ok()?;
        Some(self.file_label(&canonical))
    }

    /// The name of the canonical file `canonical` in an error: [`Self::label`] for a file of a package, else its path
    /// relative to the app.
    pub(crate) fn file_label(&self, canonical: &Path) -> String {
        self.owner_of(canonical).map_or_else(|| display(&self.app, canonical), |index| self.label(index, canonical))
    }

    /// The map of the imports between packages of the build.
    pub(crate) fn imports(&self) -> &PackageImports {
        &self.imports
    }

    /// Whether `id` is app code: under the app (no `node_modules` part) or under a package directory (no `node_modules`
    /// part below it).
    pub(crate) fn is_client_code(&self, id: &str) -> bool {
        let path = Path::new(crate::web::split_query(id).0);
        path.strip_prefix(&self.app).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules"))
            || self.owner_of(path).is_some()
            || self.under_link(path)
    }

    /// The name of the file `canonical` of package `index` in an error: its path relative to the app through the
    /// package's link path (`packages/<name>/<path>`, `node_modules/<npm>/<path>`), whatever the place of the package is
    /// on this machine.
    pub(crate) fn label(&self, index: usize, canonical: &Path) -> String {
        let (name, dir, _) = &self.packages[index];
        let rest = canonical.strip_prefix(dir).unwrap_or(canonical);
        let base = self.labels.get(name).cloned().unwrap_or_else(|| format!("packages/{name}"));
        format!("{base}/{}", rest.to_string_lossy().replace('\\', "/"))
    }
}

/// The owners of a client build, lent by `with` for one answer at a time: the build's lock is held only for each
/// question of the `?optional` step, not for its parse (transform hooks run in parallel).
struct LentOwners<'a, W> {
    with: &'a W,
    importer: &'a str,
}

impl<W: Fn(&mut dyn FnMut(&ClientOwners))> OptionalJudge for LentOwners<'_, W> {
    fn presence(&self, specifier: &str) -> Option<Result<bool, BuildError>> {
        let mut answer = None;
        (self.with)(&mut |owners| answer = owners.optional_presence(self.importer, specifier));
        answer
    }

    fn names_package(&self, npm: &str) -> bool {
        let mut answer = false;
        (self.with)(&mut |owners| answer = owners.imports.names_package(npm));
        answer
    }

    /// A client build may import client code.
    fn is_client_code(&self, _specifier: &str) -> bool {
        false
    }
}

/// The `?optional` step of the `transform` hook of a client build (ruling 10) on the module text `code` of `id`, with the
/// owners of the build that `with` lends: the new module text (`None`: the module stays as it is), and the members that
/// the module uses of its optional imports and of its `import * as` of a package of the map, for the member check. The
/// step is for app code only.
///
/// # Errors
///
/// The refusal, with the key that sorts it among the refusals of the build (the importer as the error names it).
pub(crate) fn optional_step(
    with: &impl Fn(&mut dyn FnMut(&ClientOwners)),
    id: &str,
    code: &str,
) -> Result<(Option<String>, Vec<MemberUse>), (String, BuildError)> {
    let mut label = None;
    with(&mut |owners| label = owners.optional_label(id, code));
    let Some(label) = label else { return Ok((None, Vec::new())) };
    let Some(source_type) = crate::syntax::source_type(crate::web::split_query(id).0) else { return Ok((None, Vec::new())) };
    match optional::rewrite(source_type, &label, code, &LentOwners { with, importer: id }) {
        Ok(Some(rewritten)) => Ok(((rewritten.code != code).then_some(rewritten.code), rewritten.members)),
        Ok(None) => Ok((None, Vec::new())),
        Err(error) => Err((label, error)),
    }
}

#[cfg(test)]
mod native_module_tests {
    use super::*;

    fn needing(module: &str) -> Vec<ClientPackage> {
        vec![ClientPackage {
            name: "notes".into(),
            version: "1.0.0".into(),
            dir: PathBuf::from("packages/notes"),
            companion: None,
            companion_missing: None,
            routes: None,
            public_routes: None,
            nav: None,
            settings: Vec::new(),
            help: None,
            native_modules: vec![module.into()],
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        }]
    }

    /// A `package.json` that is absent is an io error, and one that is not JSON is `package_json_invalid`; each names the
    /// file by its relative path, and a set with no module reads no file.
    #[test]
    fn an_unreadable_package_json_is_an_io_error() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path();
        let error = native_modules_of(app, &needing("m")).unwrap_err();
        assert!(matches!(&error, BuildError::Io { action: "read", path, .. } if path == Path::new("package.json")), "{error:?}");
        std::fs::write(app.join("package.json"), "{ not json").unwrap();
        let error = native_modules_of(app, &needing("m")).unwrap_err();
        assert_eq!(error.code(), "package_json_invalid", "{error:?}");
        assert!(error.to_string().starts_with("package.json: "), "{error}");
        assert!(!error.to_string().contains(app.to_str().unwrap()), "{error}");
        assert_eq!(native_modules_of(app, &[]).unwrap(), Vec::<String>::new());
    }
}

/// Final pass (Task 11): the directory of a companion, and the link roots of the owners.
#[cfg(test)]
mod companion_tests {
    use super::*;

    const NPM: &str = "@acme/x-client";

    fn write(root: &Path, relative: &str) {
        let file = root.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}").unwrap();
    }

    /// The package `name` with the directory `dir`; a companion `NPM` when `companion`.
    fn package(name: &str, dir: PathBuf, companion: bool) -> ClientPackage {
        ClientPackage {
            name: name.into(),
            version: "1.0.0".into(),
            dir,
            companion: companion.then(|| NPM.to_string()),
            companion_missing: None,
            routes: None,
            public_routes: None,
            nav: None,
            settings: Vec::new(),
            help: None,
            native_modules: Vec::new(),
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        }
    }

    /// A workspace `<root>` with the app `<root>/app` (canonical paths) and the companion link `<app>/node_modules/NPM`
    /// to `target`.
    fn workspace(target: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        let app = root.join("app");
        write(&app, "package.json");
        write(&root, &format!("{target}/package.json"));
        std::fs::create_dir_all(app.join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(root.join(target), app.join("node_modules").join(NPM)).unwrap();
        (dir, root, app)
    }

    /// A companion inside the directory of another package, and a companion that holds another package (an operator
    /// package outside the app), are `rust_client_dir` naming that package. Twin: a companion of its own passes.
    #[test]
    fn a_companion_inside_or_around_another_package_is_refused() {
        let (_dir, _root, app) = workspace("app/packages/notes/inner");
        let notes = package("notes", app.join("packages/notes"), false);
        let companion = package("x", app.join("node_modules").join(NPM), true);
        let error = check_client_packages(&app, &[notes, companion]).unwrap_err();
        assert!(matches!(&error, BuildError::RustClientDir { package, other } if package == "x" && other == "notes"), "{error:?}");

        let (_dir, root_b, app_b) = workspace("outer");
        let operator = package("ext", root_b.join("outer/ext"), false);
        write(&root_b, "outer/ext/package.json");
        let companion_b = package("x", app_b.join("node_modules").join(NPM), true);
        let error = check_client_packages(&app_b, &[operator, companion_b]).unwrap_err();
        assert!(matches!(&error, BuildError::RustClientDir { package, other } if package == "x" && other == "ext"), "{error:?}");

        // The twin: the same companion with no other package.
        let (_dir, _root, app_c) = workspace("store/x");
        check_client_packages(&app_c, &[package("x", app_c.join("node_modules").join(NPM), true)]).unwrap();
    }

    /// The lookup of the build finds the companion at another place than the load of the app did (the install changed
    /// in between): `rust_client_moved`, not a build from the old place. Twin: the same place passes.
    #[test]
    fn a_companion_found_at_another_place_is_refused() {
        let (_dir, root, app) = workspace("store/x");
        let stale = package("x", root.join("node_modules").join(NPM), true);
        let error = check_client_packages(&app, &[stale]).unwrap_err();
        assert_eq!(error.code(), "rust_client_moved", "{error:?}");
        assert!(!error.to_string().contains(root.to_str().unwrap()), "{error}");
        check_client_packages(&app, &[package("x", app.join("node_modules").join(NPM), true)]).unwrap();
    }

    /// A hoisted companion has the label `../node_modules/<npm>`; its link root is the normalized path, the form that a
    /// module id has.
    #[test]
    fn the_link_root_of_a_hoisted_companion_is_normalized() {
        let (_dir, root, app) = workspace("store/x");
        std::fs::create_dir_all(root.join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(root.join("store/x"), root.join("node_modules").join(NPM)).unwrap();
        let hoisted = package("x", root.join("node_modules").join(NPM), true);
        let owners = ClientOwners::new(&app, &[hoisted], PackageImports::default()).unwrap();
        assert_eq!(owners.labels["x"], format!("../node_modules/{NPM}"));
        assert_eq!(owners.links, [root.join("node_modules").join(NPM), app.join("../node_modules").join(NPM)]);
        assert!(owners.under_link(&root.join("node_modules").join(NPM).join("routes/index.tsx")));
    }

    /// Ruling 6 of plan package-mounts: a package with only public routes has a client part, so `ferrobase:packages`
    /// lists it.
    #[test]
    fn public_routes_are_a_client_part() {
        let mut only_public = package("drive", PathBuf::from("packages/drive"), false);
        assert!(!only_public.has_client_parts());
        only_public.public_routes = Some("public-routes".into());
        assert!(only_public.has_client_parts());
    }

    /// The public routes of a companion are a directory inside it, as its routes are: `rust_client_path` with the field
    /// `publicRoutes`. Twin: a directory of the companion passes.
    #[test]
    fn the_public_routes_of_a_companion_are_inside_it() {
        let (_dir, root, app) = workspace("store/x");
        let mut companion = package("x", app.join("node_modules").join(NPM), true);
        companion.public_routes = Some("public".into());
        let error = check_client_packages(&app, std::slice::from_ref(&companion)).unwrap_err();
        assert!(matches!(&error, BuildError::RustClientPath { package, field } if package == "x" && *field == "publicRoutes"), "{error:?}");
        std::fs::create_dir_all(root.join("store/x/public")).unwrap();
        check_client_packages(&app, &[companion]).unwrap();
    }

    /// Final review of 4e, M4: an operator package (a directory outside the app with no link in it) is named
    /// `packages/<name>/…` in errors, never by a path that climbs out of the app.
    #[test]
    fn an_operator_package_is_named_by_its_package() {
        let (_dir, root, app) = workspace("store/x");
        write(&root, "data/packages/extra/routes/index.tsx");
        let extra = package("extra", root.join("data/packages/extra"), false);
        let owners = ClientOwners::new(&app, &[extra], PackageImports::default()).unwrap();
        let file = root.join("data/packages/extra/routes/index.tsx");
        assert_eq!(owners.name_outside_app(&file).as_deref(), Some("packages/extra/routes/index.tsx"));
        assert_eq!(shown_dir_label(&app, &root.join("data/packages/extra"), "extra"), "packages/extra");
    }
}
