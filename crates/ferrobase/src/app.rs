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
    manifest::{CompiledManifest, ConfigType, ManifestError},
    npm::{AppPin, NpmName},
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
    /// An npm package of the base set that the package manager of the app installed (ruling 20 of plan 4g), or an operator
    /// package from npm or from git, in the module tree of the data directory.
    Npm {
        /// The canonical package directory `<app>/node_modules/<npm name>`, or the target of the link
        /// `<data>/packages/sources/<name>/<link name>` (`<version>`, or `<version>_git_<16 hex>` for a git package).
        dir: PathBuf,
        /// The npm name that `ferrobase.packages` gives, the source of an operator row, or the `name` of the
        /// `package.json` of a package from git.
        npm: NpmName,
        /// The stored source JSON of an operator package from git (section 8); `None` for any other package.
        git: Option<serde_json::Value>,
    },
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
            // The stored source of a package from git: its spec, its commit and its tree value (no resolved text).
            (PackageSource::Npm { git: Some(git), .. }, _) => git.clone(),
            // Ruling 21 of plan 4g: the package manager of the app owns the integrity of what it installed.
            (PackageSource::Npm { npm, .. }, _) => serde_json::json!({ "npm": npm.as_str(), "integrity": null }),
        }
    }

    /// The directory of a JS package (local or npm); `None` for a Rust package.
    #[must_use]
    pub fn local_dir(&self) -> Option<&Path> {
        match &self.source {
            PackageSource::Local { dir } | PackageSource::Npm { dir, .. } => Some(dir),
            PackageSource::Rust(_) => None,
        }
    }

    /// The npm name of an npm package; `None` for another source.
    #[must_use]
    pub fn npm(&self) -> Option<&NpmName> {
        match &self.source {
            PackageSource::Npm { npm, .. } => Some(npm),
            PackageSource::Local { .. } | PackageSource::Rust(_) => None,
        }
    }

    /// The Rust package; `None` for a JS package.
    #[must_use]
    pub fn rust(&self) -> Option<&Arc<dyn RustPackage>> {
        match &self.source {
            PackageSource::Local { .. } | PackageSource::Npm { .. } => None,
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
    /// The map of the imports between packages by npm name (plan package-imports), read at the load.
    pub(crate) package_imports: ferrobase_build::PackageImports,
    /// The build identity of this load (plan G85, ruling 2): the client builds, the server bundle and `build.json` of
    /// the load all hold this one value.
    pub(crate) build: ferrobase_data::BuildIdentity,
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

/// The base set of the app in `dir`: each directory of `packages/` with its manifest, each npm package that
/// `ferrobase.packages` names (from `node_modules`, ruling 20 of plan 4g), and each installed Rust package of `rust`
/// (ruling 8), checked as a set, in dependency order. `read` gets each file that the manifest bundles of `packages/` read.
///
/// # Errors
/// `package_unavailable` (a `ManifestError`) for a bare name in `package.json` at `ferrobase.packages` that `rust` lacks;
/// `npm_name` for a name with `@` or `/` that is not an npm name; `package_list` for a value that is not a list of
/// texts; a [`PackageLoadFailed`] with each directory that is not a package directory (`manifest_name`, `manifest_path`),
/// each directory or npm package that has the name of a package of the binary (`package_name_reserved_by_binary`), each
/// npm package that is not in `node_modules` (`npm_package_missing`) or has no manifest (`npm_not_a_package`), each name
/// that a directory and an npm package both give (`package_name_taken`), and each error of the load of a manifest
/// (`manifest_missing` and the others), in the order of the names; the failures of `check_set` (a `SetCheckFailed` in the chain, one line for each,
/// with its code); an error that is not a `ManifestError` (a thread that panicked, a file that cannot be read) at once.
pub(crate) async fn base_set(dir: &Path, read: &mut BTreeSet<PathBuf>, rust: &RustPackages) -> anyhow::Result<Vec<Package>> {
    installed_set(dir, read, rust, &[], None).await
}

/// The error of a local operator package whose directory is gone or holds another package (ruling 4 of plan 4c).
fn source_gone(name: &str, path: &str, why: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "package_source_gone: the operator package {name} was installed from {path}, and {why}; put the directory back, or run `ferrobase package uninstall {name} --files-gone` with no server"
    )
}

/// Where an operator row of the module tree comes from.
enum TreeSource<'a> {
    /// npm: the npm name of its source.
    Npm(&'a str),
    /// git: its stored source JSON; the npm name is the `name` of the `package.json` of its directory (RL6).
    Git(serde_json::Value),
}

/// The operator package of an npm or a git row: its directory is the link `<data>/packages/sources/<name>/<link name>`
/// (ruling 16 of plan 4g; `<version>`, or `<version>_git_<16 hex of its commit>` for a git row), which names the package
/// directory of the module tree. A link that is gone, or a directory with another package, is `package_source_gone`.
async fn npm_operator_package(
    app: &Path,
    data: Option<&Path>,
    row: &PackageRow,
    from: TreeSource<'_>,
    name: PackageName,
) -> anyhow::Result<(Package, CompiledManifest)> {
    let kind = if matches!(from, TreeSource::Git(_)) { "git" } else { "npm" };
    let Some(data) = data else {
        bail!("the operator package {} comes from {kind}, and this load has no data directory to find its files in", row.name);
    };
    let link = crate::operation::npm::source_link_path(data, row);
    let shown = link.to_string_lossy().into_owned();
    let dir = link.canonicalize().map_err(|_| source_gone(&row.name, &shown, "that link is gone"))?;
    // A link that someone changed must not make the server load code from outside the module tree.
    let tree = data.join("packages").join("modules").canonicalize();
    if !tree.is_ok_and(|tree| dir.starts_with(tree)) {
        return Err(source_gone(&row.name, &shown, "that link leaves the module tree"));
    }
    if !dir.join("manifest.ts").is_file() {
        return Err(source_gone(&row.name, &shown, "that directory has no manifest.ts now"));
    }
    let (npm, git) = match from {
        TreeSource::Npm(npm) => {
            let npm = NpmName::parse(npm)
                .with_context(|| format!("the source of the package {} names {npm:?}, which is not an npm name", row.name))?;
            (npm, None)
        }
        TreeSource::Git(git) => {
            let label = format!("the package.json of the package {} from git", row.name);
            let read = read_package_json(&dir, &row.name, &label).map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
            let npm = read.name.ok_or_else(|| source_gone(&row.name, &shown, "that directory has no package.json with a name"))?;
            (npm, Some(git))
        }
    };
    let label = format!("node_modules/{}/manifest.ts", npm.as_str());
    let manifest = crate::manifest::load_manifest_dir(app, &dir, npm.as_str(), &label).await?;
    if manifest.name != row.name {
        return Err(source_gone(&row.name, &shown, &format!("that directory holds the package {} now", manifest.name)));
    }
    let stored = Grants::parse(&row.grants)
        .map_err(|error| anyhow::anyhow!("the column grants of the package {} is not valid: {error}", row.name))?;
    let grants = Grants::effective(&stored, &asked_of(&manifest));
    Ok((
        Package { name, source: PackageSource::Npm { dir, npm, git }, manifest: manifest.clone(), origin: Origin::Operator, grants },
        manifest,
    ))
}

/// The packages that the operator rows of `_packages` name, with their manifests (rulings 4 and 36 of plan 4c). A Rust
/// row whose package the binary lacks gives no package: the start refuses it with `package_unavailable` by the row. `data`
/// is the data directory, which an npm row needs.
async fn operator_packages(
    app: &Path,
    data: Option<&Path>,
    rows: &[PackageRow],
    rust: &RustPackages,
) -> anyhow::Result<Vec<(Package, CompiledManifest)>> {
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
            ferrobase_json::from_str(&row.source).with_context(|| format!("the source of the package {} is not JSON", row.name))?;
        if let Some(npm) = source.get("npm").and_then(serde_json::Value::as_str) {
            found.push(npm_operator_package(app, data, row, TreeSource::Npm(npm), name).await?);
            continue;
        }
        if source.get("git").is_some_and(serde_json::Value::is_string) {
            found.push(npm_operator_package(app, data, row, TreeSource::Git(source), name).await?);
            continue;
        }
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

/// An npm package of the base set with its loaded manifest.
struct NpmLoaded {
    npm: NpmName,
    dir: PathBuf,
    manifest: CompiledManifest,
}

/// The rules of a local package's name, for the names that the manifests of the npm packages give (ruling 20 of plan
/// 4g): the name of a Rust package of the binary is `package_name_reserved_by_binary`; a name that a directory of
/// `packages/` or another npm package also gives is `package_name_taken`, naming both sources.
fn npm_name_failures(local: &[PackageDir], npm: &[NpmLoaded], rust: &RustPackages) -> Vec<ManifestError> {
    let mut failures = Vec::new();
    for (index, loaded) in npm.iter().enumerate() {
        let name = loaded.manifest.name.as_str();
        let source = format!("node_modules/{}", loaded.npm.as_str());
        let failure = |code: &'static str, message: String| ManifestError {
            code,
            package: name.to_string(),
            file: format!("{source}/manifest.ts"),
            field: String::new(),
            message,
        };
        if rust.find(name).is_some() {
            let message = format!("the package {source} has the name {name}, which is the name of a Rust package of the binary");
            failures.push(failure("package_name_reserved_by_binary", message));
            continue;
        }
        let other = local.iter().find(|entry| entry.name.as_str() == name).map(|entry| format!("packages/{}", entry.name)).or_else(|| {
            npm[..index]
                .iter()
                .find(|earlier| earlier.manifest.name == loaded.manifest.name)
                .map(|earlier| format!("node_modules/{}", earlier.npm.as_str()))
        });
        if let Some(other) = other {
            let message = format!("the package name {name} is given by {other} and by {source}");
            failures.push(failure("package_name_taken", message));
        }
    }
    failures
}

/// The fields of a package's `package.json` that the imports between packages read (rulings 1 and 5 of plan
/// package-imports).
#[derive(Default)]
struct PackageJson {
    /// `name`, an npm name.
    name: Option<NpmName>,
    /// `exports`; none is an empty map: the package publishes nothing.
    exports: ferrobase_build::PackageExports,
}

/// Reads `<dir>/package.json` of the package `package`, named `label` in an error. No file is the default: no name and
/// no entries.
///
/// # Errors
/// `package_exports` for a file that cannot be read, is not JSON, or has a bad `exports` map; the code of
/// `NpmName::parse` for a `name` that is not an npm name.
fn read_package_json(dir: &Path, package: &str, label: &str) -> Result<PackageJson, ManifestError> {
    let refuse = |code: &'static str, field: String, message: String| ManifestError {
        code,
        package: package.to_string(),
        file: label.to_string(),
        field,
        message,
    };
    let text = match std::fs::read_to_string(dir.join("package.json")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(PackageJson::default()),
        Err(error) => return Err(refuse("package_exports", String::new(), format!("{label} cannot be read: {error}"))),
    };
    let json: serde_json::Value = ferrobase_json::from_str(&text)
        .map_err(|error| refuse("package_exports", String::new(), format!("{label} is not JSON: {error}")))?;
    let name = match json.get("name") {
        None => None,
        Some(serde_json::Value::String(name)) => {
            Some(NpmName::parse(name).map_err(|error| refuse(error.code, "name".to_string(), error.message))?)
        }
        Some(_) => return Err(refuse("npm_name", "name".to_string(), format!("the name in {label} must be an npm name"))),
    };
    let exports = match json.get("exports") {
        None => ferrobase_build::PackageExports::default(),
        Some(value) => ferrobase_build::parse_exports(value).map_err(|error| {
            let field = error.key.as_ref().map_or_else(|| "exports".to_string(), |key| format!("exports[{key:?}]"));
            refuse("package_exports", field, format!("{label}: {error}"))
        })?,
    };
    Ok(PackageJson { name, exports })
}

/// The failures of the `package.json` of each package of `packages/` and each npm package of the base set (ruling 1 of
/// plan package-imports): a bad `exports` map or `name` stops the load beside the other failures of the set.
fn package_json_failures(local: &[PackageDir], npm: &[NpmLoaded]) -> Vec<ManifestError> {
    let local = local.iter().map(|entry| (entry.dir.as_path(), entry.name.as_str(), format!("packages/{}/package.json", entry.name)));
    let npm = npm
        .iter()
        .map(|loaded| (loaded.dir.as_path(), loaded.manifest.name.as_str(), format!("node_modules/{}/package.json", loaded.npm.as_str())));
    local.chain(npm).filter_map(|(dir, package, label)| read_package_json(dir, package, &label).err()).collect()
}

/// The most entries of `ferrobase.optionalPackages`.
const MAX_OPTIONAL_PACKAGES: usize = 256;

/// The app's `package.json` in `dir`, or `None` when there is none.
///
/// # Errors
/// A `package.json` that cannot be read or is not JSON.
fn app_package_json(dir: &Path) -> anyhow::Result<Option<serde_json::Value>> {
    let file = dir.join("package.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", file.display())),
    };
    ferrobase_json::from_str(&text).map(Some).with_context(|| format!("{} is not JSON", file.display()))
}

/// The field of the app's client-only folders.
const CLIENT_ONLY_FIELD: &str = "ferrobase.clientOnly";

/// The folders of the app that hold no client code of the app: the packages, the npm modules and the static files. A
/// client-only folder of the app is none of them, holds none of them and is inside none of them.
const NOT_CLIENT_ONLY: [&str; 3] = ["packages", "node_modules", "public"];

/// `ferrobase.clientOnly` of the app's parsed `package.json` `json`, for the app in `dir` (Q11 of plan
/// wrong-side-imports): the folders of the app whose files server code may not import, relative to the app, with the one
/// trailing `/` dropped. No key, `null`, or no `package.json` is no folder.
///
/// # Errors
/// `app_client_only` for a bad value, or a folder that cannot be read (the message keeps the io error); the app, or one
/// of `packages/`, `node_modules/` and `public/`, that cannot be read.
fn shell_client_only_of(dir: &Path, json: Option<&serde_json::Value>) -> anyhow::Result<Vec<String>> {
    use ferrobase_packages::manifest::{MAX_CLIENT_ONLY, is_client_only_text};
    let Some(json) = json else { return Ok(Vec::new()) };
    // A `ferrobase` that is not an object names no folder here; the auth load of the start refuses it.
    let Ok(Some(value)) = ferrobase_config::app_key(json, ferrobase_config::AppKey::ClientOnly) else { return Ok(Vec::new()) };
    let refuse = |field: String, message: String| {
        anyhow::Error::new(ManifestError {
            code: "app_client_only",
            package: String::new(),
            file: "package.json".to_string(),
            field,
            message,
        })
    };
    let whole = || CLIENT_ONLY_FIELD.to_string();
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(entries) = value.as_array() else {
        return Err(refuse(whole(), format!("{CLIENT_ONLY_FIELD} must be a list of folders of the app ([\"components\"])")));
    };
    if entries.len() > MAX_CLIENT_ONLY {
        return Err(refuse(whole(), format!("{CLIENT_ONLY_FIELD} has {} entries; at most {MAX_CLIENT_ONLY}", entries.len())));
    }
    let app = dir.canonicalize().with_context(|| format!("cannot read {}", dir.display()))?;
    // The real directories that no folder may be, hold or be inside; one that is not there holds no file.
    let mut kept = Vec::new();
    for name in NOT_CLIENT_ONLY {
        match app.join(name).canonicalize() {
            Ok(real) => kept.push(real),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("cannot read {}", app.join(name).display())),
        }
    }
    let mut found: Vec<String> = Vec::with_capacity(entries.len());
    let mut real_found: Vec<PathBuf> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let field = format!("{CLIENT_ONLY_FIELD}[{index}]");
        let Some(text) = entry.as_str() else {
            return Err(refuse(field, format!("each entry of {CLIENT_ONLY_FIELD} must be a text: a folder of the app")));
        };
        // Escaped: a control, line separator or bidi character never reaches a terminal or a log raw.
        let shown: String = text.chars().take(40).flat_map(char::escape_debug).collect();
        let fail = |reason: &str| refuse(field.clone(), format!("{CLIENT_ONLY_FIELD} names \"{shown}\": {reason}"));
        let folder = text.strip_suffix('/').unwrap_or(text);
        if !is_client_only_text(folder) {
            return Err(fail(
                "a folder is a relative path of normal parts with / (at most 255 bytes), and no part starts with . or is node_modules",
            ));
        }
        if folder.split('/').next().is_some_and(|first| NOT_CLIENT_ONLY.contains(&first)) {
            return Err(fail("a client-only folder of the app must not be or be inside packages/, node_modules/ or public/"));
        }
        if found.iter().any(|other| other == folder) {
            return Err(fail("a folder is given two times"));
        }
        if found.iter().any(|other| Path::new(other).starts_with(folder) || Path::new(folder).starts_with(other)) {
            return Err(fail("a folder is inside another folder of ferrobase.clientOnly, or holds one"));
        }
        let real = match app.join(folder).canonicalize() {
            Ok(real) => real,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(fail("the folder does not exist")),
            Err(error) => return Err(fail(&format!("the folder cannot be read ({error})"))),
        };
        if !real.is_dir() {
            return Err(fail("the path is not a directory"));
        }
        // A link inside the app is judged by its real directory: it may not leave the app, be the app, or reach a kept
        // directory or another folder of the list.
        if real == app || !real.starts_with(&app) {
            return Err(fail("the real directory of the folder (through a link) is the app or is outside it"));
        }
        let apart = |other: &PathBuf| !other.starts_with(&real) && !real.starts_with(other);
        if !kept.iter().all(apart) || !real_found.iter().all(apart) {
            return Err(fail(
                "the real directory of the folder (through a link) is, holds or is inside packages/, node_modules/, public/ or another folder of ferrobase.clientOnly",
            ));
        }
        found.push(folder.to_string());
        real_found.push(real);
    }
    Ok(found)
}

/// `ferrobase.optionalPackages` of the app's parsed `package.json` `json` (spec 14.4.5): the npm name of each package
/// that the shell imports with `?optional`, by package name. No key, or no `package.json`, is an empty map (ruling 20).
///
/// # Errors
/// `app_optional_packages` for a value that is not an object of at most 256 package names, each with an npm name, or that
/// gives two packages one npm name.
fn shell_optional_of(json: Option<&serde_json::Value>) -> anyhow::Result<BTreeMap<String, String>> {
    let Some(json) = json else { return Ok(BTreeMap::new()) };
    // A `ferrobase` that is not an object names no package here; the auth load of the start refuses it.
    let Ok(Some(value)) = ferrobase_config::app_key(json, ferrobase_config::AppKey::OptionalPackages) else {
        return Ok(BTreeMap::new());
    };
    let refuse = |field: String, message: String| {
        anyhow::Error::new(ManifestError {
            code: "app_optional_packages",
            package: String::new(),
            file: "package.json".to_string(),
            field,
            message,
        })
    };
    let whole = "ferrobase.optionalPackages".to_string();
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let Some(entries) = value.as_object() else {
        return Err(refuse(
            whole,
            "ferrobase.optionalPackages must be an object of package names, each with its npm name ({\"calendar\": \"@acme/calendar\"})"
                .to_string(),
        ));
    };
    if entries.len() > MAX_OPTIONAL_PACKAGES {
        return Err(refuse(whole, format!("ferrobase.optionalPackages has {} entries; at most {MAX_OPTIONAL_PACKAGES}", entries.len())));
    }
    let mut found = BTreeMap::new();
    // The package that each npm name was given to first: the build takes the first package of a duplicate and
    // `ferrobase types` the last (final review I2 of plan package-imports).
    let mut givers: BTreeMap<String, String> = BTreeMap::new();
    for (name, npm) in entries {
        let shown: String = name.chars().take(40).flat_map(char::escape_debug).collect();
        let field = format!("ferrobase.optionalPackages[\"{shown}\"]");
        if PackageName::parse(name).is_err() {
            return Err(refuse(field, format!("ferrobase.optionalPackages names {shown}, which is not a package name")));
        }
        let Some(npm) = npm.as_str().and_then(|npm| NpmName::parse(npm).ok()) else {
            return Err(refuse(field, format!("the value of {shown} in ferrobase.optionalPackages must be an npm name (@scope/name)")));
        };
        if let Some(first) = givers.insert(npm.as_str().to_string(), shown.clone()) {
            let message = format!(
                "ferrobase.optionalPackages gives the packages \"{first}\" and \"{shown}\" one npm name {}; give each package its own",
                npm.as_str()
            );
            return Err(refuse(field, message));
        }
        found.insert(name.clone(), npm.as_str().to_string());
    }
    Ok(found)
}

/// The build identity of the app in `dir` with `packages` (plan G85): the env of the process ([`identity_env`]), the
/// `.git` of the app and of each local package, the `gitHead` of each npm package, and the version of this binary.
///
/// # Errors
/// A set `FERROBASE_BUILD_COMMIT` or `SOURCE_DATE_EPOCH` with a bad value (`invalid_build_commit`,
/// `invalid_source_date_epoch`); the [`ferrobase_build::BuildError`] stays in the chain, and its message does not hold
/// the value.
pub(crate) fn build_identity_of(dir: &Path, packages: &[Package]) -> anyhow::Result<ferrobase_data::BuildIdentity> {
    let list: Vec<ferrobase_build::IdentityPackage> = packages
        .iter()
        .map(|package| ferrobase_build::IdentityPackage {
            name: package.name.as_str().to_string(),
            version: package.manifest.version.clone(),
            commit: match &package.source {
                PackageSource::Local { dir } => ferrobase_build::CommitSource::Repository(dir.clone()),
                PackageSource::Npm { dir, .. } => ferrobase_build::CommitSource::PackageJson(dir.clone()),
                PackageSource::Rust(_) => ferrobase_build::CommitSource::None,
            },
        })
        .collect();
    Ok(ferrobase_build::read_build_identity(dir, &list, &identity_env(), env!("CARGO_PKG_VERSION"))?)
}

/// The two env values of the build identity, from the process environment (plan G85, ruling 3).
fn identity_env() -> ferrobase_build::IdentityEnv {
    ferrobase_build::IdentityEnv {
        build_commit: std::env::var_os(ferrobase_build::BUILD_COMMIT_ENV),
        source_date_epoch: std::env::var_os(ferrobase_build::SOURCE_DATE_EPOCH_ENV),
    }
}

/// Checks `ferrobase.packageRoutes` of the app's parsed `package.json` `json` (ruling 4 of plan package-mounts) with the
/// check of the build, and that no URL path of its `dir` and `publicDir` is, holds or is below a declared top-level path
/// of an installed Rust package of `packages`: the core gives such a path to the package before any page of the web
/// shell. No `package.json` is no mount.
///
/// # Errors
/// `app_package_routes`.
fn package_routes_of(json: Option<&serde_json::Value>, packages: &[Package]) -> anyhow::Result<()> {
    let Some(json) = json else { return Ok(()) };
    let refuse = |field: String, message: String| {
        anyhow::Error::new(ManifestError {
            code: "app_package_routes",
            package: String::new(),
            file: "package.json".to_string(),
            field,
            message,
        })
    };
    let mounts = match ferrobase_build::package_mounts_of(json) {
        Ok(mounts) => mounts,
        Err(ferrobase_build::BuildError::AppPackageRoutes { field, reason }) => return Err(refuse(field, reason)),
        Err(error) => return Err(anyhow::Error::new(error)),
    };
    let overlaps =
        |path: &str, declared: &str| crate::rust_runtime::belongs(path, declared) || crate::rust_runtime::belongs(declared, path);
    for (field, path) in mounts.url_paths() {
        for decl in packages.iter().filter_map(|package| package.rust()).map(|package| package.decl()) {
            if let Some(declared) = decl.top_level_paths.iter().find(|declared| overlaps(&path, declared)) {
                let message = format!(
                    "{field} mounts the pages of the packages at {path}, which overlaps the path {declared} of the package {}; take another directory",
                    decl.name
                );
                return Err(refuse(field.to_string(), message));
            }
        }
    }
    Ok(())
}

/// The map of the imports between packages of `packages` of the app in `dir` (rulings 1 and 5 of plan package-imports):
/// the npm name and the `exports` of each JS package from its `package.json` (an npm package has the name of its
/// source), the companion of a Rust package with no entries, the peers of each manifest, and the shell's
/// `ferrobase.optionalPackages` and `ferrobase.clientOnly`.
///
/// # Errors
/// A [`PackageLoadFailed`] with each bad `package.json` (`package_exports`, `npm_name`); `app_optional_packages`;
/// `app_client_only`; `app_package_routes`; the app's `package.json` that cannot be read or is not JSON;
/// `package_npm_name_taken` for two packages with one npm name, or a shell entry that another npm name contradicts.
pub(crate) fn package_imports_of(dir: &Path, packages: &[Package]) -> anyhow::Result<ferrobase_build::PackageImports> {
    let mut found = Vec::with_capacity(packages.len());
    let mut failed = Vec::new();
    for package in packages {
        let name = package.name.as_str();
        let (npm, package_dir, exports) = match &package.source {
            PackageSource::Rust(_) => {
                let Some(ClientDir { dir: link, companion: Some(companion), .. }) = client_dir_of(dir, package) else { continue };
                (Some(companion), link, ferrobase_build::PackageExports::default())
            }
            PackageSource::Npm { dir: package_dir, npm, .. } => {
                let label = format!("node_modules/{}/package.json", npm.as_str());
                match read_package_json(package_dir, name, &label) {
                    Ok(read) => (Some(npm.as_str().to_string()), package_dir.clone(), read.exports),
                    Err(failure) => {
                        failed.push(failure);
                        continue;
                    }
                }
            }
            PackageSource::Local { dir: package_dir } => {
                let label = match package.origin {
                    Origin::App => format!("packages/{name}/package.json"),
                    Origin::Operator => package_dir.join("package.json").to_string_lossy().into_owned(),
                };
                match read_package_json(package_dir, name, &label) {
                    Ok(read) => (read.name.map(|npm| npm.as_str().to_string()), package_dir.clone(), read.exports),
                    Err(failure) => {
                        failed.push(failure);
                        continue;
                    }
                }
            }
        };
        let manifest = &package.manifest;
        found.push(ferrobase_build::ImportingPackage {
            name: name.to_string(),
            npm,
            dir: package_dir.canonicalize().unwrap_or(package_dir),
            schema: manifest.schema.clone(),
            exports,
            required_peers: manifest.required_peers().into_iter().map(str::to_string).collect(),
            optional_peers: manifest.optional_peers.clone(),
            peer_sources: manifest.peer_sources.clone(),
            client_only: manifest.client.only.clone(),
        });
    }
    if !failed.is_empty() {
        failed.sort_by(|a, b| a.package.cmp(&b.package));
        return Err(PackageLoadFailed(failed).into());
    }
    // One read of `package.json` for the three keys: two reads could see two versions of the file.
    let json = app_package_json(dir)?;
    let shell = shell_optional_of(json.as_ref())?;
    let shell_client_only = shell_client_only_of(dir, json.as_ref())?;
    package_routes_of(json.as_ref(), packages)?;
    // Typed: `build --json` finds the code `package_npm_name_taken` by a downcast.
    ferrobase_build::PackageImports::new(found, shell, shell_client_only).map_err(anyhow::Error::new)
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
    data: Option<&Path>,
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
    let mut npm_loaded = Vec::with_capacity(named.npm.len());
    for npm in &named.npm {
        let package_dir = match npm_package_dir(dir, npm) {
            Ok(package_dir) => package_dir,
            Err(failure) => {
                failed.push(failure);
                continue;
            }
        };
        let label = format!("node_modules/{}/manifest.ts", npm.as_str());
        match crate::manifest::load_manifest_dir(dir, &package_dir, npm.as_str(), &label).await {
            Ok(manifest) => npm_loaded.push(NpmLoaded { npm: npm.clone(), dir: package_dir, manifest }),
            Err(error) => failed.push(error.downcast::<ManifestError>()?),
        }
    }
    failed.extend(npm_name_failures(&loaded, &npm_loaded, rust));
    failed.extend(package_json_failures(&loaded, &npm_loaded));
    if !failed.is_empty() {
        failed.sort_by(|a, b| a.package.cmp(&b.package));
        return Err(PackageLoadFailed(failed).into());
    }
    let mut js = manifests.clone();
    js.extend(npm_loaded.iter().map(|loaded| loaded.manifest.clone()));
    let installed = install_rust(&named.rust, &js, rust)?;
    let operators = operator_packages(dir, data, operator, rust).await?;
    let mut all = js;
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
    for NpmLoaded { npm, dir: package_dir, manifest } in npm_loaded {
        // `compile_js` checked the name of the manifest.
        let name =
            PackageName::parse(&manifest.name).with_context(|| format!("the npm package {} has no valid package name", npm.as_str()))?;
        let grants = asked_of(&manifest);
        by_name.insert(
            manifest.name.clone(),
            Package { name, source: PackageSource::Npm { dir: package_dir, npm, git: None }, manifest, origin: Origin::App, grants },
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

/// The names of `ferrobase.packages`, by source.
#[derive(Default)]
struct Named {
    /// The bare names: Rust packages of the binary.
    rust: Vec<String>,
    /// The names with `@` or `/`: npm packages in `node_modules` of the app (ruling 20 of plan 4g).
    npm: Vec<NpmName>,
}

/// `ferrobase.packages` of `package.json` names packages that come from a source (ruling 12 of plan 4a-1): a bare name is
/// a Rust package of the binary and a name with `@` or `/` is an npm package that the package manager of the app
/// installed (ruling 20 of plan 4g). An empty list is fine.
fn check_package_sources(dir: &Path, rust: &RustPackages) -> anyhow::Result<Named> {
    let file = dir.join("package.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Named::default()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", file.display())),
    };
    let json: serde_json::Value = ferrobase_json::from_str(&text).with_context(|| format!("{} is not JSON", file.display()))?;
    // A `ferrobase` that is not an object names no package here; the auth load of the start refuses it.
    let Ok(Some(packages)) = ferrobase_config::app_key(&json, ferrobase_config::AppKey::Packages) else {
        return Ok(Named::default());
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
    let not_a_list = || {
        refuse(
            "package_list",
            "",
            "ferrobase.packages must be a list of package names: the name of a Rust package of the binary, or an npm name (@scope/name)"
                .to_string(),
        )
    };
    let Some(list) = packages.as_array() else {
        return Err(not_a_list());
    };
    let mut named = Named::default();
    for item in list {
        let Some(name) = item.as_str() else { return Err(not_a_list()) };
        let shown: String = name.chars().take(40).flat_map(char::escape_debug).collect();
        if name.contains('@') || name.contains('/') {
            let npm = NpmName::parse(name).map_err(|error| refuse(error.code, &shown, error.message))?;
            if !named.npm.contains(&npm) {
                named.npm.push(npm);
            }
            continue;
        }
        if rust.find(name).is_none() {
            let message = format!("ferrobase.packages names {shown}, which is not a Rust package of this binary");
            return Err(refuse("package_unavailable", &shown, message));
        }
        named.rust.push(name.to_string());
    }
    Ok(named)
}

/// A failure of the npm package `npm` of the base set, named by the file `node_modules/<npm>/manifest.ts`.
fn npm_failure(code: &'static str, npm: &NpmName, message: String) -> ManifestError {
    ManifestError {
        code,
        package: npm.as_str().to_string(),
        file: format!("node_modules/{}/manifest.ts", npm.as_str()),
        field: String::new(),
        message,
    }
}

/// The canonical package directory of the npm package `npm` of the base set (ruling 20 of plan 4g):
/// `<app>/node_modules/<npm>`, whose `package.json` has the name `npm` (`npm_package_missing` else) and which holds a
/// `manifest.ts` (`npm_not_a_package` else).
fn npm_package_dir(app: &Path, npm: &NpmName) -> Result<PathBuf, ManifestError> {
    let shown = format!("node_modules/{}", npm.as_str());
    let missing = |why: &str| {
        npm_failure(
            "npm_package_missing",
            npm,
            format!("ferrobase.packages names {}, and {shown} {why}; install it with the package manager of the app", npm.as_str()),
        )
    };
    let mut linked = app.join("node_modules");
    for part in npm.path_parts() {
        linked.push(part);
    }
    let Ok(dir) = linked.canonicalize() else { return Err(missing("does not exist")) };
    let Ok(text) = std::fs::read_to_string(dir.join("package.json")) else { return Err(missing("has no package.json")) };
    let name = ferrobase_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|json| json.get("name").and_then(serde_json::Value::as_str).map(str::to_string));
    if name.as_deref() != Some(npm.as_str()) {
        return Err(missing("has a package.json of another package"));
    }
    if !dir.join("manifest.ts").is_file() {
        return Err(npm_failure(
            "npm_not_a_package",
            npm,
            format!("{shown} has no manifest.ts: it is an npm package, not a Ferrobase package"),
        ));
    }
    Ok(dir)
}

/// The framework pins of the app in `app` (ruling 5 of plan 4g): each name of `dependencies` of the root `package.json`
/// that `<app>/node_modules/<name>/package.json` holds, with the version there, in name order. A key that is not an npm
/// name, a package that is not in `node_modules`, or a version that is not a version is no pin.
///
/// # Errors
/// A root `package.json` that cannot be read or is not JSON.
pub fn npm_pins(app: &Path) -> anyhow::Result<Vec<AppPin>> {
    let file = app.join("package.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", file.display())),
    };
    let json: serde_json::Value = ferrobase_json::from_str(&text).with_context(|| format!("{} is not JSON", file.display()))?;
    let Some(dependencies) = json.get("dependencies").and_then(serde_json::Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut pins = Vec::new();
    for key in dependencies.keys() {
        let Ok(name) = NpmName::parse(key) else { continue };
        let mut path = app.join("node_modules");
        for part in name.path_parts() {
            path.push(part);
        }
        let Ok(installed) = std::fs::read_to_string(path.join("package.json")) else { continue };
        let version = ferrobase_json::from_str::<serde_json::Value>(&installed)
            .ok()
            .and_then(|json| json.get("version").and_then(serde_json::Value::as_str).map(str::to_string))
            .and_then(|text| ferrobase_packages::npm::NpmVersion::parse(&text).ok());
        if let Some(version) = version {
            pins.push(AppPin { name, version });
        }
    }
    pins.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(pins)
}

/// The client parts of `packages` of the app in `dir`, in name order (see [`App::client_packages`]).
pub(crate) fn client_packages_of(dir: &Path, packages: &[Package]) -> ferrobase_build::ClientPackages {
    // Each installed package, also one with no client part: an entry to its slot is never left out (spec 14.5).
    let installed: BTreeSet<&str> = packages.iter().map(|package| package.name.as_str()).collect();
    let mut found: Vec<_> = packages.iter().filter_map(|package| client_package_of(dir, package, &installed)).collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Where the client files of a package are.
struct ClientDir {
    /// The directory, a link path.
    dir: PathBuf,
    /// The npm name of the companion of a Rust package.
    companion: Option<String>,
    /// The npm name of a companion that is not installed.
    missing: Option<String>,
}

/// The directory of the client files of `package`. `None` for a Rust package with no client part.
fn client_dir_of(app: &Path, package: &Package) -> Option<ClientDir> {
    let npm = match &package.source {
        // An npm package of the base set is read through its link `<app>/node_modules/<npm>` (ruling 38 of plan 4e), never
        // through the place in a store of the app's package manager. An operator package from npm is in the module tree
        // of the data directory, outside the app: its bare imports resolve from its canonical place in the tree.
        PackageSource::Npm { npm, .. } if package.origin == Origin::App => {
            let mut dir = app.join("node_modules");
            dir.extend(npm.path_parts());
            return Some(ClientDir { dir, companion: None, missing: None });
        }
        PackageSource::Local { dir } | PackageSource::Npm { dir, .. } => {
            return Some(ClientDir { dir: dir.clone(), companion: None, missing: None });
        }
        PackageSource::Rust(rust) => rust.decl().client?.npm,
    };
    // Where Node's lookup finds the companion: the app's `node_modules` or one above it (a hoisted workspace). The link
    // path, never the canonical place in a store: the build reads the files through it.
    let (dir, missing) = match ferrobase_build::companion_link(app, npm) {
        Ok(Some(link)) => (link, None),
        Ok(None) => (app.join("node_modules").join(npm), Some(npm.to_string())),
        Err(error) => {
            // The check at the start of each build looks again and stops with this read error.
            tracing::warn!(package = %package.name, npm, %error, "the companion npm package of a Rust package cannot be read");
            (app.join("node_modules").join(npm), None)
        }
    };
    Some(ClientDir { dir, companion: Some(npm.to_string()), missing })
}

/// The client parts of one package of the set `installed`; `None` for a Rust package with no client part.
fn client_package_of(app: &Path, package: &Package, installed: &BTreeSet<&str>) -> Option<ferrobase_build::ClientPackage> {
    let ClientDir { dir, companion, missing: companion_missing } = client_dir_of(app, package)?;
    let manifest = &package.manifest;
    let name = package.name.as_str();
    let full_key = |key: &str| format!("pkg.{name}.{key}");
    let client = &manifest.client;
    Some(ferrobase_build::ClientPackage {
        name: name.to_string(),
        version: manifest.version.clone(),
        dir,
        companion,
        companion_missing,
        routes: client.routes.clone(),
        public_routes: client.public_routes.clone(),
        nav: client.nav.as_ref().map(|nav| ferrobase_build::ClientNav {
            label: nav.label.clone(),
            icon: nav.icon.clone(),
            order: nav.order,
        }),
        settings: client
            .settings
            .iter()
            .map(|screen| ferrobase_build::ClientSettings {
                id: screen.id.clone(),
                label: screen.label.clone(),
                component: screen.component.clone(),
            })
            .collect(),
        help: client.help.clone(),
        native_modules: manifest.native_modules.clone(),
        schema: manifest.schema.clone(),
        required_peers: manifest.required_peers().into_iter().map(str::to_string).collect(),
        optional_peers: {
            let mut peers = manifest.optional_peers.clone();
            peers.sort();
            peers
        },
        absent_optional_peers: {
            let mut peers: Vec<String> =
                manifest.optional_peers.iter().filter(|peer| !installed.contains(peer.as_str())).cloned().collect();
            peers.sort();
            peers
        },
        slot_types: client.slot_types.clone(),
        slots: client
            .slots
            .iter()
            .flat_map(|(slot, entries)| {
                entries.iter().map(|entry| ferrobase_build::ClientSlotEntry {
                    slot: slot.clone(),
                    module: entry.module.clone(),
                    order: entry.order,
                })
            })
            .collect(),
        help_tokens: client.help_tokens.iter().map(|(token, source)| (token.clone(), full_key(&source.setting))).collect(),
        config_bools: manifest.config.iter().filter(|(_, key)| key.key_type == ConfigType::Bool).map(|(key, _)| full_key(key)).collect(),
    })
}

impl App {
    /// Loads the base set of `packages/*` (each manifest, checked as a set, in dependency order) and the merged schema of
    /// their `schema.ts` files, with `manager_roles` in the core rules (`marker`, the setting `auth.managerRoles`) and in
    /// the audit set (`managers`, the roles of a manager). The core text in `compiled` has the roles filled in, so the
    /// schema version changes with them (spec 5.1 of 1c).
    ///
    /// # Errors
    /// An app directory that is not there; each error of `base_set`; a schema that does not build, is not valid or cannot
    /// be merged (the error names the file).
    ///
    /// The base set only: a load with the operator rows of `_packages` (rulings 4 and 36 of plan 4c) goes through
    /// `load_in`, which has the data directory that those rows need.
    pub async fn load(dir: &Path, manager_roles: &crate::core_package::ManagerRoles, rust: RustPackages) -> anyhow::Result<App> {
        App::load_with_files(dir, &mut BTreeSet::new(), manager_roles, rust, &[], None).await
    }

    /// As `load`, with the data directory `data` and the rows `operator` of `_packages`: each row of origin `operator`
    /// adds its package to the set, and one from npm has its files in the data directory (ruling 16 of plan 4g).
    ///
    /// # Errors
    /// As `load`; `package_source_gone` for an npm row whose link in `<data>/packages/sources/` is gone.
    pub async fn load_in(
        dir: &Path,
        data: &Path,
        manager_roles: &crate::core_package::ManagerRoles,
        rust: RustPackages,
        operator: &[PackageRow],
    ) -> anyhow::Result<App> {
        App::load_with_files(dir, &mut BTreeSet::new(), manager_roles, rust, operator, Some(data)).await
    }

    /// As `load`; `read` gets each file that the schema bundles read (canonical), also when the load fails: the dev
    /// session watches them (spec 7, the class Server), so that the fix of such a file loads the app again.
    ///
    /// # Errors
    /// As `load`.
    pub async fn load_with_files(
        dir: &Path,
        read: &mut BTreeSet<PathBuf>,
        manager_roles: &crate::core_package::ManagerRoles,
        rust: RustPackages,
        operator: &[PackageRow],
        data: Option<&Path>,
    ) -> anyhow::Result<App> {
        let packages = installed_set(dir, read, &rust, operator, data).await?;
        let package_imports = package_imports_of(dir, &packages)?;
        let build = build_identity_of(dir, &packages)?;
        let (schema, texts) = crate::schema::compiled_schemas_with_files(dir, &packages, read, manager_roles).await?;
        let compiled = texts.into_iter().map(|(name, json)| (name.to_string(), json)).collect();
        Ok(App { dir: dir.to_path_buf(), schema, packages, compiled, rust, package_imports, build })
    }

    /// The build identity of this load (plan G85): the app's commit and build time, each package's version and commit,
    /// and the version of the binary.
    #[must_use]
    pub fn build_identity(&self) -> ferrobase_data::BuildIdentity {
        self.build.clone()
    }

    /// The map of the imports between packages by npm name (plan package-imports): the npm name and the `exports` of
    /// each package, its peers, and the shell's `ferrobase.optionalPackages`, as the load read them.
    #[must_use]
    pub fn package_imports(&self) -> ferrobase_build::PackageImports {
        self.package_imports.clone()
    }

    /// The client parts of each package of the app, in name order (ruling 3): each JS package, and each Rust package whose
    /// decl has a client part, with its companion `<app>/node_modules/<npm>` (the link path, ruling 38). An inactive Rust
    /// package is in the list too (ruling 60): the build does not know the state.
    #[must_use]
    pub fn client_packages(&self) -> ferrobase_build::ClientPackages {
        client_packages_of(&self.dir, &self.packages)
    }

    /// The registries of the core (`ferrobase.audit`), then of the installed Rust packages, in dependency order (ruling
    /// 20). An inactive package keeps its registries.
    ///
    /// # Errors
    /// Two registries with one name: each decl is checked alone, and a Rust package declares only names that start with
    /// its own name, never `ferrobase`, so this is a bug of the binary.
    pub fn catalogue(&self) -> Result<Catalogue, CatalogueError> {
        let rust = self.packages.iter().filter_map(Package::rust).flat_map(|package| package.decl().registries.iter().copied());
        let decls: Vec<_> = std::iter::once(ferrobase_js::audit::AUDIT_DECL).chain(rust).collect();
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

    /// The names of the JS packages of the app: only these can start a package session, and only their package sessions
    /// stay live (R19). A Rust package has no route call that starts one.
    #[must_use]
    pub fn js_package_names(&self) -> BTreeSet<String> {
        self.packages.iter().filter(|package| package.rust().is_none()).map(|package| package.name.as_str().to_string()).collect()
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

    /// The memory limit in bytes of the route and `rpc.define` calls of each JS package whose manifest gives
    /// `routeMemoryMb`, as the manifest asks: the pool cuts it to the operator maximum (`Bundle::route_memory`, ruling 16
    /// of user-sql-read).
    #[must_use]
    pub fn route_memory(&self) -> BTreeMap<PackageName, usize> {
        self.packages
            .iter()
            .filter(|package| package.rust().is_none())
            .filter_map(|package| {
                let mb = usize::try_from(package.manifest.route_memory_mb?).unwrap_or(usize::MAX);
                Some((package.name.clone(), mb.saturating_mul(1024 * 1024)))
            })
            .collect()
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

    /// `base` with the catalogue and the package settings of this app (ruling 20), and the engine counts `counts` of the
    /// start that the pool belongs to (ruling 6 of plan 9-0): each pool of one start gets the same value.
    ///
    /// # Errors
    /// The catalogue does not build (see [`App::catalogue`]).
    pub fn pool_settings(
        &self,
        base: PoolSettings,
        config: Arc<ferrobase_js::PackageConfig>,
        counts: &Arc<ferrobase_js::EngineCounts>,
    ) -> anyhow::Result<PoolSettings> {
        Ok(PoolSettings {
            registries: self.catalogue().context("the registries of the core and of the Rust packages are not valid")?,
            package_config: config,
            counts: counts.clone(),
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
        core_package::{MANAGER_ROLES_MARKER, ManagerRoles, compiled_schema},
        schema_version::schema_version,
    };

    /// A change of `auth.managerRoles` changes the core rules, so it gives a new schema version (spec 5.1 of 1c).
    #[tokio::test]
    async fn the_schema_version_has_the_manager_roles() {
        let dir = ferrobase_testlog::private_tempdir();
        let managers = vec!["owner".to_string(), "admin".to_string()];
        let roles = ManagerRoles::for_test(managers.clone(), managers.clone());
        // No data directory: no operator rows.
        let none = App::load(dir.path(), &ManagerRoles::NONE, RustPackages::default()).await.expect("app");
        let owners = App::load(dir.path(), &roles, RustPackages::default()).await.expect("app");
        let again = App::load(dir.path(), &roles, RustPackages::default()).await.expect("app");
        let version = |app: &App| schema_version(&app.compiled, &[]);
        assert_ne!(version(&none), version(&owners));
        assert_eq!(version(&owners), version(&again));
        // The hashed core text is the one with the roles filled in.
        assert_eq!(owners.compiled, [("ferrobase".to_string(), compiled_schema(&managers).expect("filled"))]);
        assert!(!owners.compiled[0].1.contains(MANAGER_ROLES_MARKER));
    }

    /// The review of Task 17 of 5d: a schema that fails still names the files that its bundle read, so that the fix of a
    /// file that it imports starts the backend procedure again.
    #[tokio::test]
    async fn a_load_that_fails_names_the_files_that_the_schema_bundles_read() {
        let dir = ferrobase_testlog::private_tempdir();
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
        assert!(App::load_with_files(&app, &mut read, &ManagerRoles::NONE, RustPackages::default(), &[], None).await.is_err());
        assert!(read.contains(&app.join("packages/notes/schema.ts")), "{read:#?}");
        assert!(read.contains(&app.join("packages/notes/h2.ts")), "{read:#?}");
    }

    /// Ruling 16 of plan wrong-side-imports: the map has the `client.only` folders of each JS manifest; a Rust package
    /// has none (ruling 15).
    #[tokio::test]
    async fn the_map_has_the_client_only_folders() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(app.join("packages/notes/client")).unwrap();
        std::fs::write(
            app.join("packages/notes/manifest.ts"),
            "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' }, client: { only: ['client'] } }\n",
        )
        .unwrap();
        // `fbclient` needs its peer `fbtest`, which has no client part.
        std::fs::write(app.join("package.json"), r#"{"ferrobase": {"packages": ["fbtest", "fbclient"]}}"#).unwrap();
        let rust = RustPackages::new(vec![
            std::sync::Arc::new(ferrobase_pkg_fbtest::Fbtest::default()),
            std::sync::Arc::new(ferrobase_pkg_fbtest::ClientProbe),
        ])
        .unwrap();
        let loaded = App::load(&app, &ManagerRoles::NONE, rust).await.expect("app");
        let folders: BTreeSet<(String, Vec<String>)> = loaded
            .package_imports
            .packages()
            .iter()
            .filter(|package| package.name != "fbtest")
            .map(|package| (package.name.clone(), package.client_only.clone()))
            .collect();
        let expected: BTreeSet<(String, Vec<String>)> =
            [("notes".to_string(), vec!["client".to_string()]), ("fbclient".to_string(), Vec::new())].into();
        assert_eq!(folders, expected);
    }

    /// An app in `<tempdir>/app` with the folders `app`, `components`, `lib`, `packages/x`, `node_modules`, `public` and
    /// `<tempdir>/x`, and `ferrobase.clientOnly` set to `value` (no key for `None`).
    fn app_with_client_only(value: Option<serde_json::Value>) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap().join("app");
        for folder in ["app", "components", "lib", "packages/x", "node_modules", "public"] {
            std::fs::create_dir_all(app.join(folder)).unwrap();
        }
        std::fs::create_dir_all(dir.path().join("x")).unwrap();
        let json = value.map_or_else(|| serde_json::json!({}), |value| serde_json::json!({ "ferrobase": { "clientOnly": value } }));
        std::fs::write(app.join("package.json"), json.to_string()).unwrap();
        (dir, app)
    }

    /// `ferrobase.clientOnly` of the app in `app`, as the load reads it.
    fn client_only_of(app: &Path) -> anyhow::Result<Vec<String>> {
        super::shell_client_only_of(app, super::app_package_json(app)?.as_ref())
    }

    /// Q11 of plan wrong-side-imports: `ferrobase.clientOnly` gives its folders with the one trailing `/` dropped; no key
    /// and `null` give none.
    #[tokio::test]
    async fn the_app_key_client_only_gives_its_folders() {
        let read = |value: Option<serde_json::Value>| {
            let (_dir, app) = app_with_client_only(value);
            client_only_of(&app).map_err(|error| error.to_string())
        };
        let rows = [
            (Some(serde_json::json!(["app", "components/"])), vec!["app", "components"]),
            (Some(serde_json::Value::Null), vec![]),
            (None, vec![]),
        ];
        for (value, want) in rows {
            let want: Vec<String> = want.into_iter().map(String::from).collect();
            assert_eq!(read(value.clone()), Ok(want), "{value:?}");
        }
        let (_dir, app) = app_with_client_only(Some(serde_json::json!(["components"])));
        // `packages/x` has no manifest, so the load would refuse it.
        std::fs::remove_dir_all(app.join("packages")).unwrap();
        let loaded = App::load(&app, &ManagerRoles::NONE, RustPackages::default()).await.expect("app");
        assert_eq!(loaded.package_imports.shell_client_only(), ["components".to_string()]);
    }

    /// Q11 and D1 of plan wrong-side-imports: each bad value of `ferrobase.clientOnly` is `app_client_only` of
    /// `package.json`, and the message repeats an entry escaped.
    #[test]
    fn a_bad_app_key_client_only_is_refused() {
        let seventeen: Vec<String> = (0..17).map(|index| format!("f{index}")).collect();
        let rows = [
            serde_json::json!(["packages"]),
            serde_json::json!(["packages/x"]),
            serde_json::json!(["node_modules"]),
            serde_json::json!(["."]),
            serde_json::json!(["public"]),
            serde_json::json!(["../x"]),
            serde_json::json!(seventeen),
            serde_json::json!("components"),
            serde_json::json!([1]),
            serde_json::json!(["components", "components/"]),
            serde_json::json!(["app", "app/x"]),
            serde_json::json!(["gone"]),
            serde_json::json!(["/abs"]),
            serde_json::json!([".hidden"]),
            serde_json::json!(["a\u{202e}b"]),
        ];
        let mut wrong = Vec::new();
        for value in rows {
            let (_dir, app) = app_with_client_only(Some(value.clone()));
            match client_only_of(&app) {
                Ok(folders) => wrong.push(format!("{value}: taken as {folders:?}")),
                Err(error) => match error.downcast_ref::<super::ManifestError>() {
                    Some(failure)
                        if failure.code == "app_client_only"
                            && failure.file == "package.json"
                            && failure.field.starts_with("ferrobase.clientOnly")
                            && !failure.message.contains('\u{202e}') => {}
                    _ => wrong.push(format!("{value}: {error:?}")),
                },
            }
        }
        assert!(wrong.is_empty(), "expected app_client_only, got:\n{}", wrong.join("\n"));
    }

    /// A folder that cannot be read (here a link to itself) is `app_client_only`, and the message keeps the io error.
    #[test]
    fn an_app_client_only_folder_that_cannot_be_read_keeps_the_io_error() {
        let (_dir, app) = app_with_client_only(Some(serde_json::json!(["loop"])));
        std::os::unix::fs::symlink(app.join("loop"), app.join("loop")).unwrap();
        let io_error = app.join("loop").canonicalize().unwrap_err();
        let result = client_only_of(&app);
        let failure = result.as_ref().err().and_then(|error| error.downcast_ref::<super::ManifestError>());
        let found = failure.map(|failure| (failure.code, failure.message.contains(&io_error.to_string())));
        assert_eq!(found, Some(("app_client_only", true)), "{result:?}");
    }

    /// A link inside the app is judged by its real directory: `ui` that leads to `packages/x` is refused.
    #[test]
    fn a_linked_app_client_only_folder_is_judged_where_it_leads() {
        let (_dir, app) = app_with_client_only(Some(serde_json::json!(["ui"])));
        std::os::unix::fs::symlink(app.join("packages/x"), app.join("ui")).unwrap();
        let result = client_only_of(&app);
        let code = result.as_ref().err().and_then(|error| error.downcast_ref::<super::ManifestError>()).map(|failure| failure.code);
        assert_eq!(code, Some("app_client_only"), "{result:?}");
    }
}
