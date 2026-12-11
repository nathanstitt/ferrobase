//! An app directory: its packages and the merged schema.
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ferrobase_data::{PackageName, Schema};

pub struct Package {
    pub name: PackageName,
    pub dir: PathBuf,
}

pub struct App {
    pub dir: PathBuf,
    pub schema: Schema,
    pub packages: Vec<Package>,
    /// The compiled schema JSON of core (with the manager roles filled in) and of each package that has a
    /// `schema.ts`, as (package, JSON), core first. The schema version hashes them.
    pub compiled: Vec<(String, String)>,
}

/// The directories `packages/*` of the app in `dir`, in name order. The directory name is the package name.
pub(crate) fn packages(dir: &Path) -> anyhow::Result<Vec<Package>> {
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
                let name = PackageName::parse(&text)
                    .with_context(|| format!("the package directory packages/{text} does not have a valid package name"))?;
                packages.push(Package { name, dir: path });
            }
        }
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packages)
}

impl App {
    /// Lists `packages/*` in name order and loads the merged schema of their `schema.ts` files, with
    /// `manager_roles` (the setting `auth.managerRoles`) in the core rules. The core text in `compiled` has the
    /// roles filled in, so the schema version changes with them (spec 5.1).
    pub async fn load(dir: &Path, manager_roles: &[String]) -> anyhow::Result<App> {
        let packages = packages(dir)?;
        let (schema, texts) = crate::schema::compiled_schemas(dir, &packages, manager_roles).await?;
        let compiled = texts.into_iter().map(|(name, json)| (name.to_string(), json)).collect();
        Ok(App { dir: dir.to_path_buf(), schema, packages, compiled })
    }
}

#[cfg(test)]
mod tests {
    use super::App;
    use crate::{
        core_package::{MANAGER_ROLES_MARKER, compiled_schema},
        schema_version::schema_version,
    };

    /// A change of `auth.managerRoles` changes the core rules, so it gives a new schema version (spec 5.1).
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
}
