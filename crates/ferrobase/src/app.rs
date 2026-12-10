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
    /// The compiled schema JSON of core and of each package that has a `schema.ts`, as (package, JSON), core first.
    /// The schema version hashes them.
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
    /// Lists `packages/*` in name order and loads the merged schema of their `schema.ts` files.
    pub async fn load(dir: &Path) -> anyhow::Result<App> {
        Ok(App::load_with_files(dir).await?.0)
    }

    /// As `load`, and each file that the schema bundles read (canonical, sorted): the dev session watches them
    /// (spec 7, the class Server).
    pub async fn load_with_files(dir: &Path) -> anyhow::Result<(App, Vec<PathBuf>)> {
        let packages = packages(dir)?;
        let (schema, texts, files) = crate::schema::compiled_schemas_with_files(dir, &packages).await?;
        let mut compiled = vec![(PackageName::core().to_string(), crate::core_package::COMPILED_SCHEMA.to_string())];
        compiled.extend(texts.into_iter().map(|(name, json)| (name.to_string(), json)));
        Ok((App { dir: dir.to_path_buf(), schema, packages, compiled }, files))
    }
}
