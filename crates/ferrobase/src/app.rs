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

/// The directories `packages/*` of the app in `dir`, in name order. The directory name is the package name.
pub(crate) fn packages(dir: &Path) -> anyhow::Result<Vec<PackageDir>> {
    if !dir.is_dir() {
        bail!("the app directory {} does not exist", dir.display());
    }
    let mut packages = Vec::new();
    let packages_dir = dir.join("packages");
    if packages_dir.is_dir() {
        for entry in std::fs::read_dir(&packages_dir).context("cannot read the directory packages")? {
            let path = entry?.path();
            if path.is_dir() {
                let text = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let name = match path.file_name().and_then(|n| n.to_str()).map(PackageName::parse) {
                    Some(Ok(name)) => name,
                    refused => {
                        let reason = match refused {
                            Some(Err(error)) => error.to_string(),
                            _ => "the name is not UTF-8".to_string(),
                        };
                        let shown: String = text.chars().take(40).flat_map(char::escape_debug).collect();
                        return Err(anyhow::Error::new(ManifestError {
                            code: "manifest_name",
                            package: shown.clone(),
                            file: format!("packages/{shown}/manifest.ts"),
                            field: String::new(),
                            message: format!("the package directory packages/{shown} does not have a valid package name: {reason}"),
                        }));
                    }
                };
                packages.push(PackageDir { name, dir: path });
            }
        }
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packages)
}

/// The base set of the app in `dir`: each directory of `packages/` with its manifest, checked as a set, in dependency
/// order. `read` gets each file that the manifest bundles read.
///
/// # Errors
/// `manifest_missing` for a directory with no `manifest.ts`; each error of `load_manifest`; `package_source_later` for a
/// name in `package.json` at `ferrobase.packages`; the failures of `check_set` (a `SetCheckFailed` in the chain, one line
/// for each, with its code).
pub(crate) async fn base_set(dir: &Path, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<Vec<Package>> {
    let listed = packages(dir)?;
    check_package_sources(dir)?;
    let mut manifests = Vec::with_capacity(listed.len());
    for entry in &listed {
        manifests.push(crate::manifest::load_manifest(dir, entry.name.as_str(), read).await?);
    }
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
    bail!(
        "package_source_later: package.json ferrobase.packages names packages from a source, which this version cannot load; \
         make each package a directory of packages/"
    )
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
