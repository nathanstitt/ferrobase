//! An app directory: its packages and the merged schema.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use ferrobase_data::{PackageName, Schema};
use ferrobase_packages::{
    manifest::{CompiledManifest, ManifestError},
    set::check_set,
    version::PackageVersion,
};

/// One package of the base set.
pub struct Package {
    /// The name of the package; it is the name of its directory.
    pub name: PackageName,
    /// The directory `packages/<name>` of the app.
    pub dir: PathBuf,
    /// The compiled manifest.
    pub manifest: CompiledManifest,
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

/// The app: its base set and the merged schema.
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

/// The base set of the app in `dir`: each directory of `packages/` with its manifest, checked as a set, in dependency
/// order. `read` gets each file that the manifest bundles read.
///
/// # Errors
/// `package_source_later` (a `ManifestError`) for a name in `package.json` at `ferrobase.packages`; a
/// [`PackageLoadFailed`] with each directory that is not a package directory (`manifest_name`, `manifest_path`) and each
/// error of `load_manifest` of a manifest (`manifest_missing` and the others), in the order of the names; the failures of
/// `check_set` (a `SetCheckFailed` in the chain, one line for each, with its code); an error that is not a `ManifestError`
/// (a thread that panicked, a file that cannot be read) at once.
pub(crate) async fn base_set(dir: &Path, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<Vec<Package>> {
    let Scan { listed, mut failed } = scan(dir)?;
    check_package_sources(dir)?;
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
    let listed = loaded;
    let binary =
        PackageVersion::parse(env!("CARGO_PKG_VERSION")).context("the version of the ferrobase binary is not a package version")?;
    let order = check_set(&manifests, &binary)?;
    let mut by_name: BTreeMap<String, Package> = listed
        .into_iter()
        .zip(manifests)
        .map(|(entry, manifest)| (manifest.name.clone(), Package { name: entry.name, dir: entry.dir, manifest }))
        .collect();
    Ok(order.iter().filter_map(|name| by_name.remove(name.as_str())).collect())
}

/// `ferrobase.packages` of `package.json` names packages that come from a source (ruling 12 of plan 4a-1): a bare name is
/// a Rust package and a name with `@` or `/` is an npm package. This version has neither source; an empty list is fine.
fn check_package_sources(dir: &Path) -> anyhow::Result<()> {
    let file = dir.join("package.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", file.display())),
    };
    let json: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("{} is not JSON", file.display()))?;
    let Some(packages) = json.get("ferrobase").and_then(|ferrobase| ferrobase.get("packages")) else {
        return Ok(());
    };
    if packages.as_array().is_some_and(Vec::is_empty) {
        return Ok(());
    }
    Err(anyhow::Error::new(ManifestError {
        code: "package_source_later",
        package: String::new(),
        file: "package.json".to_string(),
        field: "ferrobase.packages".to_string(),
        message:
            "ferrobase.packages names packages from a source, which this version cannot load; make each package a directory of packages/"
                .to_string(),
    }))
}

impl App {
    /// Loads the base set of `packages/*` (each manifest, checked as a set, in dependency order) and the merged schema of
    /// their `schema.ts` files, with `manager_roles` (the setting `auth.managerRoles`) in the core rules. The core text
    /// in `compiled` has the roles filled in, so the schema version changes with them (spec 5.1 of 1c).
    ///
    /// # Errors
    /// An app directory that is not there; each error of `base_set`; a schema that does not build, is not valid or cannot
    /// be merged (the error names the file).
    pub async fn load(dir: &Path, manager_roles: &[String]) -> anyhow::Result<App> {
        App::load_with_files(dir, &mut BTreeSet::new(), manager_roles).await
    }

    /// As `load`; `read` gets each file that the schema bundles read (canonical), also when the load fails: the dev
    /// session watches them (spec 7, the class Server), so that the fix of such a file loads the app again.
    ///
    /// # Errors
    /// As `load`.
    pub async fn load_with_files(dir: &Path, read: &mut BTreeSet<PathBuf>, manager_roles: &[String]) -> anyhow::Result<App> {
        let packages = base_set(dir, read).await?;
        let (schema, texts) = crate::schema::compiled_schemas_with_files(dir, &packages, read, manager_roles).await?;
        let compiled = texts.into_iter().map(|(name, json)| (name.to_string(), json)).collect();
        Ok(App { dir: dir.to_path_buf(), schema, packages, compiled })
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, path::Path};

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
        let none = App::load(dir.path(), &[]).await.expect("app");
        let owners = App::load(dir.path(), &managers).await.expect("app");
        let again = App::load(dir.path(), &managers).await.expect("app");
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
        assert!(App::load_with_files(&app, &mut read, &[]).await.is_err());
        assert!(read.contains(&app.join("packages/notes/schema.ts")), "{read:#?}");
        assert!(read.contains(&app.join("packages/notes/h2.ts")), "{read:#?}");
    }
}
