//! An app directory: its packages and the merged schema.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, bail};
use ferrobase_data::{PackageGrants, PackageName, PackageRow, Schema, grants::Grants};
use ferrobase_js::{Catalogue, CatalogueError, PoolSettings};
use ferrobase_packages::{
    grants::asked_of,
    manifest::{CompiledManifest, ManifestError},
    rust::compile_rust,
    rust_package::{RustPackage, RustPackages},
    set::check_set,
    version::PackageVersion,
};

/// Where the code of a package comes from.
#[derive(Clone)]
pub enum PackageSource {
    /// A directory of the app.
    Local {
        /// The directory `packages/<name>` of the app.
        dir: PathBuf,
    },
    /// A Rust package of the binary.
    Rust(Arc<dyn RustPackage>),
}

/// Who installed a package (ruling 42 of plan 4c): the app (its base set, `packages/` and `ferrobase.packages`), or an
/// operator command (`ferrobase package install`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A package of the base set of the app.
    App,
    /// A package that an operator installed; its row of `_packages` is the record of it.
    Operator,
}

impl Origin {
    /// The text of `_packages.origin`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::App => "app",
            Origin::Operator => "operator",
        }
    }
}

/// One package of the installed set: the base set of the app and the operator packages.
#[derive(Clone)]
pub struct Package {
    /// The name of the package; for a local package of the app it is the name of its directory.
    pub name: PackageName,
    /// Where its code comes from.
    pub source: PackageSource,
    /// The compiled manifest.
    pub manifest: CompiledManifest,
    /// Who installed it.
    pub origin: Origin,
    /// The grants in force (ruling 10 of plan 4f): what the manifest asks for a package of the app and for a Rust
    /// package; the stored grant that the ask covers for an operator package.
    pub grants: Grants,
}

impl Package {
    /// The source as `_packages.source` stores it: `{"builtin": <crate>}` for a Rust package, `{"local":
    /// "packages/<name>"}` for a local package of the app and `{"local": <absolute canonical path>}` for a local operator
    /// package (rulings 4 and 42 of plan 4c).
    #[must_use]
    pub fn source_json(&self) -> serde_json::Value {
        match (&self.source, self.origin) {
            (PackageSource::Rust(rust), _) => serde_json::json!({ "builtin": rust.decl().crate_name }),
            (PackageSource::Local { .. }, Origin::App) => serde_json::json!({ "local": format!("packages/{}", self.name) }),
            (PackageSource::Local { dir }, Origin::Operator) => serde_json::json!({ "local": dir.to_string_lossy() }),
        }
    }

    /// The directory of a local package; `None` for a Rust package.
    #[must_use]
    pub fn local_dir(&self) -> Option<&Path> {
        match &self.source {
            PackageSource::Local { dir } => Some(dir),
            PackageSource::Rust(_) => None,
        }
    }

    /// The Rust package; `None` for a JS package.
    #[must_use]
    pub fn rust(&self) -> Option<&Arc<dyn RustPackage>> {
        match &self.source {
            PackageSource::Local { .. } => None,
            PackageSource::Rust(package) => Some(package),
        }
    }
}

/// Every failure of the directories and manifests of `packages/`, in the order of the package names. A caller that gets
/// it in an `anyhow` error can downcast to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageLoadFailed(pub Vec<ManifestError>);

impl std::fmt::Display for PackageLoadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, failure) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{failure}")?;
        }
        Ok(())
    }
}

impl std::error::Error for PackageLoadFailed {}

/// A directory of `packages/`, as the file watchers see it: with no manifest read.
pub(crate) struct PackageDir {
    pub name: PackageName,
    pub dir: PathBuf,
}

/// The app: its base set and the merged schema. A clone is what a grant change of a running server swaps in.
#[derive(Clone)]
pub struct App {
    /// The directory of the app.
    pub dir: PathBuf,
    /// The merged schema of core and the packages.
    pub schema: Schema,
    /// The base set in dependency order (ruling 11 of plan 4a-1).
    pub packages: Vec<Package>,
    /// The compiled schema JSON of core (with the manager roles filled in) and of each package that has a
    /// `schema.ts`, as (package, JSON), core first. The schema version hashes them.
    pub compiled: Vec<(String, String)>,
    /// The available Rust packages (ruling 7); the base set holds the installed ones.
    pub rust: RustPackages,
}

/// What a scan of `packages/` found: the directories that can be packages, and the entries that cannot.
struct Scan {
    listed: Vec<PackageDir>,
    failed: Vec<ManifestError>,
}

/// The entry of `packages/` at `path`, as a package directory sees it.
enum Entry {
    /// A file, a link to a file or anything else that is not a directory: ignored.
    Ignored,
    /// A directory, or a link to a directory.
    Directory,
    /// A link that leads nowhere or to a directory that holds the app: the text for the operator.
    BadLink(&'static str),
}

/// Looks at `path` without following a link twice: a link counts by its target (as `load_manifest` does).
fn entry_of(path: &Path, app: &Path) -> anyhow::Result<Entry> {
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    if !meta.is_symlink() {
        return Ok(if meta.is_dir() { Entry::Directory } else { Entry::Ignored });
    }
    let Ok(target) = path.canonicalize() else {
        return Ok(Entry::BadLink("the link does not lead to a file or a directory"));
    };
    // A package may live anywhere (a sibling repository); only a directory that holds the app is a cycle.
    Ok(match (target.is_dir(), app.starts_with(&target)) {
        (false, _) => Entry::Ignored,
        (true, false) => Entry::Directory,
        (true, true) => Entry::BadLink("the link leads to a directory that holds the app"),
    })
}

/// A failure of a directory of `packages/`, named by `shown` (the name, clipped and escaped).
fn directory_failure(code: &'static str, shown: &str, message: String) -> ManifestError {
    ManifestError { code, package: shown.to_string(), file: format!("packages/{shown}/manifest.ts"), field: String::new(), message }
}

/// Reads `packages/` of the app in `dir`: the names of the entries are sorted first, so that the order of the result does
/// not depend on the order of `read_dir`. A name that starts with `.` (`.git`, `.cache`) is not a package and is skipped.
fn scan(dir: &Path) -> anyhow::Result<Scan> {
    if !dir.is_dir() {
        bail!("the app directory {} does not exist", dir.display());
    }
    let mut scan = Scan { listed: Vec::new(), failed: Vec::new() };
    let packages_dir = dir.join("packages");
    if !packages_dir.is_dir() {
        return Ok(scan);
    }
    let app = dir.canonicalize().with_context(|| format!("cannot read {}", dir.display()))?;
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&packages_dir).context("cannot read the directory packages")? {
        names.push(entry?.file_name());
    }
    names.sort();
    for file_name in names {
        let text = file_name.to_string_lossy();
        if text.starts_with('.') {
            continue;
        }
        let shown: String = text.chars().take(40).flat_map(char::escape_debug).collect();
        let path = packages_dir.join(&file_name);
        match entry_of(&path, &app)? {
            Entry::Ignored => {}
            Entry::BadLink(why) => {
                scan.failed.push(directory_failure("manifest_path", &shown, format!("packages/{shown}: {why}")));
            }
            Entry::Directory => match file_name.to_str().map(PackageName::parse) {
                Some(Ok(name)) => scan.listed.push(PackageDir { name, dir: path }),
                refused => {
                    let reason = match refused {
                        Some(Err(error)) => error.to_string(),
                        _ => "the name is not UTF-8".to_string(),
                    };
                    let message = format!("the package directory packages/{shown} does not have a valid package name: {reason}");
                    scan.failed.push(directory_failure("manifest_name", &shown, message));
                }
            },
        }
    }
    scan.listed.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(scan)
}

/// The directories `packages/*` of the app in `dir` that can be packages, in name order, and the entries that cannot (a
/// bad name, a link that leads out): the listing of a command that must show what it can when one entry is bad.
///
/// # Errors
/// An app directory that is not there.
pub(crate) fn packages_and_failures(dir: &Path) -> anyhow::Result<(Vec<PackageDir>, Vec<ManifestError>)> {
    let scan = scan(dir)?;
    Ok((scan.listed, scan.failed))
}

/// The directories `packages/*` of the app in `dir`, in name order. The directory name is the package name.
///
/// # Errors
/// An app directory that is not there; a [`PackageLoadFailed`] with each directory that is not a package directory.
pub(crate) fn packages(dir: &Path) -> anyhow::Result<Vec<PackageDir>> {
    let scan = scan(dir)?;
    if !scan.failed.is_empty() {
        return Err(PackageLoadFailed(scan.failed).into());
    }
    Ok(scan.listed)
}

/// An installed Rust package and its compiled manifest.
type Installed = (Arc<dyn RustPackage>, CompiledManifest);

/// The base set of the app in `dir`: each directory of `packages/` with its manifest, and each installed Rust package
/// of `rust` (ruling 8), checked as a set, in dependency order. `read` gets each file that the manifest bundles read.
///
/// # Errors
/// `package_unavailable` (a `ManifestError`) for a bare name in `package.json` at `ferrobase.packages` that `rust` lacks;
/// `package_source_later` for a name of a source that is not built; a [`PackageLoadFailed`] with each directory that is not
/// a package directory (`manifest_name`, `manifest_path`), each directory that has the name of a package of the binary
/// (`package_name_reserved_by_binary`) and each error of `load_manifest` of a manifest (`manifest_missing` and the
/// others), in the order of the names; the failures of `check_set` (a `SetCheckFailed` in the chain, one line for each,
/// with its code); an error that is not a `ManifestError` (a thread that panicked, a file that cannot be read) at once.
pub(crate) async fn base_set(dir: &Path, read: &mut BTreeSet<PathBuf>, rust: &RustPackages) -> anyhow::Result<Vec<Package>> {
    installed_set(dir, read, rust, &[]).await
}

/// The error of a local operator package whose directory is gone or holds another package (ruling 4 of plan 4c).
fn source_gone(name: &str, path: &str, why: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "package_source_gone: the operator package {name} was installed from {path}, and {why}; put the directory back, or run `ferrobase package uninstall {name} --files-gone` with no server"
    )
}

/// The packages that the operator rows of `_packages` name, with their manifests (rulings 4 and 36 of plan 4c). A Rust
/// row whose package the binary lacks gives no package: the start refuses it with `package_unavailable` by the row.
async fn operator_packages(app: &Path, rows: &[PackageRow], rust: &RustPackages) -> anyhow::Result<Vec<(Package, CompiledManifest)>> {
    let mut found = Vec::new();
    for row in rows.iter().filter(|row| row.origin == Origin::Operator.as_str()) {
        let name = PackageName::parse(&row.name).with_context(|| format!("_packages names {:?}, which is not a package name", row.name))?;
        if row.kind == "rust" {
            let Some(package) = rust.find(&row.name) else { continue };
            let manifest = compile_rust(package.decl())?;
            let grants = asked_of(&manifest);
            found.push((
                Package {
                    name,
                    source: PackageSource::Rust(package.clone()),
                    manifest: manifest.clone(),
                    origin: Origin::Operator,
                    grants,
                },
                manifest,
            ));
            continue;
        }
        let source: serde_json::Value =
            serde_json::from_str(&row.source).with_context(|| format!("the source of the package {} is not JSON", row.name))?;
        let Some(path) = source.get("local").and_then(serde_json::Value::as_str) else {
            bail!("the operator package {} has the source {}, which this version cannot load", row.name, row.source);
        };
        let dir = PathBuf::from(path);
        if !dir.join("manifest.ts").is_file() {
            return Err(source_gone(&row.name, path, "that directory has no manifest.ts now"));
        }
        let manifest = crate::manifest::load_manifest_at(app, &dir).await?;
        if manifest.name != row.name {
            return Err(source_gone(&row.name, path, &format!("that directory holds the package {} now", manifest.name)));
        }
        let stored = Grants::parse(&row.grants)
            .map_err(|error| anyhow::anyhow!("the column grants of the package {} is not valid: {error}", row.name))?;
        let grants = Grants::effective(&stored, &asked_of(&manifest));
        found.push((
            Package { name, source: PackageSource::Local { dir }, manifest: manifest.clone(), origin: Origin::Operator, grants },
            manifest,
        ));
    }
    Ok(found)
}

/// The installed set: the base set of the app in `dir` ([`base_set`]) and the operator packages that `operator` (the rows
/// of `_packages`) names, checked as one set, in dependency order.
///
/// # Errors
/// Those of [`base_set`], and `package_source_gone` for a local operator package whose directory is gone.
pub(crate) async fn installed_set(
    dir: &Path,
    read: &mut BTreeSet<PathBuf>,
    rust: &RustPackages,
    operator: &[PackageRow],
) -> anyhow::Result<Vec<Package>> {
    let Scan { listed, mut failed } = scan(dir)?;
    let named = check_package_sources(dir, rust)?;
    // A name of the binary is not a directory name (spec 6.1): one namespace.
    let (reserved, listed): (Vec<_>, Vec<_>) = listed.into_iter().partition(|entry| rust.find(entry.name.as_str()).is_some());
    for entry in reserved {
        let name = entry.name.as_str();
        let message = format!("the package name {name} is a Rust package of the binary: rename the directory packages/{name}");
        failed.push(directory_failure("package_name_reserved_by_binary", name, message));
    }
    let mut manifests = Vec::with_capacity(listed.len());
    let mut loaded = Vec::with_capacity(listed.len());
    for entry in listed {
        match crate::manifest::load_manifest(dir, entry.name.as_str(), read).await {
            Ok(manifest) => {
                manifests.push(manifest);
                loaded.push(entry);
            }
            Err(error) => failed.push(error.downcast::<ManifestError>()?),
        }
    }
    if !failed.is_empty() {
        failed.sort_by(|a, b| a.package.cmp(&b.package));
        return Err(PackageLoadFailed(failed).into());
    }
    let installed = install_rust(&named, &manifests, rust)?;
    let operators = operator_packages(dir, operator, rust).await?;
    let mut all = manifests.clone();
    all.extend(installed.iter().map(|(_, manifest)| manifest.clone()));
    all.extend(operators.iter().map(|(_, manifest)| manifest.clone()));
    let binary =
        PackageVersion::parse(env!("CARGO_PKG_VERSION")).context("the version of the ferrobase binary is not a package version")?;
    let order = check_set(&all, &binary)?;
    let mut by_name: BTreeMap<String, Package> = BTreeMap::new();
    for (entry, manifest) in loaded.into_iter().zip(manifests) {
        let grants = asked_of(&manifest);
        by_name.insert(
            manifest.name.clone(),
            Package { name: entry.name, source: PackageSource::Local { dir: entry.dir }, manifest, origin: Origin::App, grants },
        );
    }
    for (package, manifest) in installed {
        let name = PackageName::parse(package.decl().name)
            .with_context(|| format!("the Rust package {} has no valid name", package.decl().name))?;
        let grants = asked_of(&manifest);
        by_name
            .insert(manifest.name.clone(), Package { name, source: PackageSource::Rust(package), manifest, origin: Origin::App, grants });
    }
    for (package, _) in operators {
        by_name.insert(package.manifest.name.clone(), package);
    }
    Ok(order.iter().filter_map(|name| by_name.remove(name.as_str())).collect())
}

/// The Rust packages that the app installs (ruling 8): each package that `named` gives, and each required peer, also of a
/// Rust package, that is an available Rust package and is not installed yet. An optional peer installs nothing.
fn install_rust(named: &[String], js: &[CompiledManifest], rust: &RustPackages) -> anyhow::Result<Vec<Installed>> {
    let mut installed: Vec<Installed> = Vec::new();
    let mut wanted: std::collections::VecDeque<(String, String)> = js
        .iter()
        .flat_map(|manifest| manifest.required_peers().into_iter().map(|peer| (manifest.name.clone(), peer.to_string())))
        .collect();
    let mut add = |package: &Arc<dyn RustPackage>, wanted: &mut std::collections::VecDeque<(String, String)>| -> anyhow::Result<()> {
        let manifest = compile_rust(package.decl())?;
        wanted.extend(manifest.required_peers().into_iter().map(|peer| (manifest.name.clone(), peer.to_string())));
        installed.push((package.clone(), manifest));
        Ok(())
    };
    let mut seen = BTreeSet::new();
    for name in named {
        // A name that `check_package_sources` passed is an available package.
        if let Some(package) = rust.find(name).filter(|_| seen.insert(name.clone())) {
            add(package, &mut wanted)?;
        }
    }
    while let Some((needer, peer)) = wanted.pop_front() {
        let Some(package) = rust.find(&peer).filter(|_| seen.insert(peer.clone())) else { continue };
        tracing::info!(
            package = %peer,
            needed_by = %needer,
            "rust_package_added_as_peer: the package {peer} is installed because the package {needer} needs it"
        );
        add(package, &mut wanted)?;
    }
    Ok(installed)
}

/// `ferrobase.packages` of `package.json` names packages that come from a source (ruling 12 of plan 4a-1): a bare name is
/// a Rust package of the binary and a name with `@` or `/` is an npm package, which no version builds yet. The result is
/// the bare names; an empty list is fine.
fn check_package_sources(dir: &Path, rust: &RustPackages) -> anyhow::Result<Vec<String>> {
    let file = dir.join("package.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", file.display())),
    };
    let json: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("{} is not JSON", file.display()))?;
    let Some(packages) = json.get("ferrobase").and_then(|ferrobase| ferrobase.get("packages")) else {
        return Ok(Vec::new());
    };
    let refuse = |code: &'static str, package: &str, message: String| {
        anyhow::Error::new(ManifestError {
            code,
            package: package.to_string(),
            file: "package.json".to_string(),
            field: "ferrobase.packages".to_string(),
            message,
        })
    };
    let later = |package: &str| {
        refuse(
            "package_source_later",
            package,
            "ferrobase.packages names a package from a source, which this version cannot load; name a package of the binary, or make the package a directory of packages/"
                .to_string(),
        )
    };
    let Some(list) = packages.as_array() else {
        return Err(later(""));
    };
    let mut names = Vec::with_capacity(list.len());
    for item in list {
        let Some(name) = item.as_str() else { return Err(later("")) };
        let shown: String = name.chars().take(40).flat_map(char::escape_debug).collect();
        if name.contains('@') || name.contains('/') {
            return Err(later(&shown));
        }
        if rust.find(name).is_none() {
            let message = format!("ferrobase.packages names {shown}, which is not a Rust package of this binary");
            return Err(refuse("package_unavailable", &shown, message));
        }
        names.push(name.to_string());
    }
    Ok(names)
}

impl App {
    /// Loads the base set of `packages/*` (each manifest, checked as a set, in dependency order) and the merged schema of
    /// their `schema.ts` files, with `manager_roles` (the setting `auth.managerRoles`) in the core rules. The core text
    /// in `compiled` has the roles filled in, so the schema version changes with them (spec 5.1 of 1c).
    ///
    /// # Errors
    /// An app directory that is not there; each error of `base_set`; a schema that does not build, is not valid or cannot
    /// be merged (the error names the file).
    ///
    /// `operator` is the rows of `_packages` of the data directory (rulings 4 and 36 of plan 4c): each row of origin
    /// `operator` adds its package to the set. A caller with no data directory passes `&[]`.
    pub async fn load(dir: &Path, manager_roles: &[String], rust: RustPackages, operator: &[PackageRow]) -> anyhow::Result<App> {
        App::load_with_files(dir, &mut BTreeSet::new(), manager_roles, rust, operator).await
    }

    /// As `load`; `read` gets each file that the schema bundles read (canonical), also when the load fails: the dev
    /// session watches them (spec 7, the class Server), so that the fix of such a file loads the app again.
    ///
    /// # Errors
    /// As `load`.
    pub async fn load_with_files(
        dir: &Path,
        read: &mut BTreeSet<PathBuf>,
        manager_roles: &[String],
        rust: RustPackages,
        operator: &[PackageRow],
    ) -> anyhow::Result<App> {
        let packages = installed_set(dir, read, &rust, operator).await?;
        let (schema, texts) = crate::schema::compiled_schemas_with_files(dir, &packages, read, manager_roles).await?;
        let compiled = texts.into_iter().map(|(name, json)| (name.to_string(), json)).collect();
        Ok(App { dir: dir.to_path_buf(), schema, packages, compiled, rust })
    }

    /// The registries of the installed Rust packages, in dependency order (ruling 20). The core declares none, and an
    /// inactive package keeps its registries.
    ///
    /// # Errors
    /// Two registries with one name: each decl is checked alone, so this is a bug of the binary.
    pub fn catalogue(&self) -> Result<Catalogue, CatalogueError> {
        let decls: Vec<_> =
            self.packages.iter().filter_map(Package::rust).flat_map(|package| package.decl().registries.iter().copied()).collect();
        Catalogue::new(&decls)
    }

    /// The installed packages and their peers (ruling 21): the packages that the code of a package may address.
    ///
    /// # Errors
    /// A peer name that is not a package name: the manifest check refuses it before.
    pub fn access(&self) -> anyhow::Result<ferrobase_data::PackageAccess> {
        let mut packages = BTreeMap::new();
        for package in &self.packages {
            packages.insert(package.name.clone(), crate::schema::peers_of(package)?);
        }
        Ok(ferrobase_data::PackageAccess::new(packages).with_relations_of(&self.schema))
    }

    /// The grants in force of each JS package (ruling 10 of plan 4f; operator packages: ruling 4).
    #[must_use]
    pub fn grants(&self) -> PackageGrants {
        PackageGrants::new(
            self.packages
                .iter()
                .filter(|package| package.rust().is_none())
                .map(|package| (package.name.clone(), package.grants.clone()))
                .collect(),
        )
    }

    /// Sets the stored grants of the operator JS packages named in `stored`: each becomes `Grants::effective(stored,
    /// asked)`. A name that is not an operator JS package of the set is left alone.
    pub fn set_grants(&mut self, stored: &BTreeMap<String, Grants>) {
        for package in &mut self.packages {
            if package.origin != Origin::Operator || package.rust().is_some() {
                continue;
            }
            if let Some(stored) = stored.get(package.name.as_str()) {
                package.grants = Grants::effective(stored, &asked_of(&package.manifest));
            }
        }
    }

    /// The grant that [`App::set_grants`] gives the operator JS package `name` for `stored`, with the manifest that this
    /// app loaded (the one of the directory): `None` when the app has no such package. One rule gives the pool, the app and
    /// a later reload.
    #[must_use]
    pub fn effective_grants(&self, name: &str, stored: &Grants) -> Option<Grants> {
        self.packages
            .iter()
            .find(|package| package.name.as_str() == name && package.origin == Origin::Operator && package.rust().is_none())
            .map(|package| Grants::effective(stored, &asked_of(&package.manifest)))
    }

    /// `base` with the catalogue and the package settings of this app (ruling 20).
    ///
    /// # Errors
    /// The catalogue does not build (see [`App::catalogue`]).
    pub fn pool_settings(&self, base: PoolSettings, config: Arc<ferrobase_js::PackageConfig>) -> anyhow::Result<PoolSettings> {
        Ok(PoolSettings {
            registries: self.catalogue().context("the registries of the Rust packages are not valid")?,
            package_config: config,
            ..base
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, path::Path};

    use ferrobase_packages::rust_package::RustPackages;

    use super::App;
    use crate::{
        core_package::{MANAGER_ROLES_MARKER, compiled_schema},
        schema_version::schema_version,
    };

    /// A change of `auth.managerRoles` changes the core rules, so it gives a new schema version (spec 5.1 of 1c).
    #[tokio::test]
    async fn the_schema_version_has_the_manager_roles() {
        let dir = tempfile::tempdir().expect("dir");
        let managers = vec!["owner".to_string(), "admin".to_string()];
        // No data directory: no operator rows.
        let none = App::load(dir.path(), &[], RustPackages::default(), &[]).await.expect("app");
        let owners = App::load(dir.path(), &managers, RustPackages::default(), &[]).await.expect("app");
        let again = App::load(dir.path(), &managers, RustPackages::default(), &[]).await.expect("app");
        let version = |app: &App| schema_version(&app.compiled, &[]);
        assert_ne!(version(&none), version(&owners));
        assert_eq!(version(&owners), version(&again));
        // The hashed core text is the one with the roles filled in.
        assert_eq!(owners.compiled, [("core".to_string(), compiled_schema(&managers).expect("filled"))]);
        assert!(!owners.compiled[0].1.contains(MANAGER_ROLES_MARKER));
    }

    /// The review of Task 17 of 5d: a schema that fails still names the files that its bundle read, so that the fix of a
    /// file that it imports starts the backend procedure again.
    #[tokio::test]
    async fn a_load_that_fails_names_the_files_that_the_schema_bundles_read() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().canonicalize().unwrap();
        let client = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../client").canonicalize().unwrap();
        std::fs::create_dir_all(app.join("node_modules/@ferrobase")).unwrap();
        std::os::unix::fs::symlink(client, app.join("node_modules/@ferrobase/client")).unwrap();
        std::fs::create_dir_all(app.join("packages/notes")).unwrap();
        std::fs::write(
            app.join("packages/notes/manifest.ts"),
            "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' } }\n",
        )
        .unwrap();
        std::fs::write(
            app.join("packages/notes/schema.ts"),
            "import { defineSchema } from '@ferrobase/client/schema'\nimport { x } from './h2'\nexport default defineSchema({})\n",
        )
        .unwrap();
        std::fs::write(app.join("packages/notes/h2.ts"), "export const x = ;\n").unwrap();
        let mut read = BTreeSet::new();
        // No data directory: no operator rows.
        assert!(App::load_with_files(&app, &mut read, &[], RustPackages::default(), &[]).await.is_err());
        assert!(read.contains(&app.join("packages/notes/schema.ts")), "{read:#?}");
        assert!(read.contains(&app.join("packages/notes/h2.ts")), "{read:#?}");
    }
}
