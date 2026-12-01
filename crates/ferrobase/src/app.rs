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

impl App {
    /// Lists `packages/*` in name order and merges the `schema.json` of each, a compiled schema. A
    /// package with no `schema.json` has no collections. The directory name is the package name.
    pub fn load(dir: &Path) -> anyhow::Result<App> {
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

        let mut schema = Schema::default();
        for package in &packages {
            let file = package.dir.join("schema.json");
            if !file.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&file).with_context(|| format!("cannot read {}", file.display()))?;
            let part = Schema::from_compiled(&package.name, &text).with_context(|| format!("{} is not a valid schema", file.display()))?;
            schema.merge(part).with_context(|| format!("{} cannot be merged", file.display()))?;
        }
        schema.validate().context("the merged schema of the packages is not valid")?;
        Ok(App { dir: dir.to_path_buf(), schema, packages })
    }
}
