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
}

/// The directories `packages/*` of the app in `dir`, in name order. The directory name is the package name.
pub(crate) fn packages(dir: &Path) -> anyhow::Result<Vec<Package>> {
    if !dir.is_dir() {
        bail!("the app directory {} does not exist", dir.display());
    }
    let mut packages = Vec::new();
    let packages_dir = dir.join("packages");
    if packages_dir.is_dir() {
        for entry in std::fs::read_dir(&packages_dir).with_context(|| format!("cannot read {}", packages_dir.display()))? {
            let path = entry?.path();
            if path.is_dir() {
                let text = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let name = PackageName::parse(&text)
                    .with_context(|| format!("the package directory {} does not have a valid package name", path.display()))?;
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
        let packages = packages(dir)?;
        let schema = crate::schema::schema_of(dir, &packages).await?;
        Ok(App { dir: dir.to_path_buf(), schema, packages })
    }
}
