//! An app directory: its packages and the merged schema.
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use ferrobase_data::Schema;

pub struct Package {
    pub name: String,
    pub dir: PathBuf,
}

pub struct App {
    pub dir: PathBuf,
    pub schema: Schema,
    pub packages: Vec<Package>,
}

impl App {
    /// Lists `packages/*` in name order and merges the `schema.json` of each. A package with no
    /// `schema.json` has no collections.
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
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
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
            let part = Schema::from_json(&text).with_context(|| format!("{} is not a valid schema", file.display()))?;
            schema.merge(part).with_context(|| format!("{} cannot be merged", file.display()))?;
        }
        Ok(App { dir: dir.to_path_buf(), schema, packages })
    }
}
