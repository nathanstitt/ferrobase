//! The inputs of a build of `ferrobase build --data` (plan 9-1, Task 9; ruling 2b): what the build of a package set of a
//! data directory was made from. `build.json` records them (`inputs`), and the open of an org of a shard computes them
//! again from the org's own set and layers and refuses a build whose inputs differ (`prebuilt_mismatch`). A supervisor can
//! use them as the key of a build that orgs with the same set share.
//!
//! The inputs: the version of the binary (its Rust packages are compiled in), the schema version and the manager roles
//! (the schema version is a define of the client code), and for each package of the set, in load order, its name,
//! version, origin, source and grants, and a SHA-256 of the files of its directory (a JS package), so that a local
//! directory whose files changed with no new version is another set.
use std::path::Path;

use anyhow::Context as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::{StartRefusal, app::App};

/// The name of the field of the inputs in `build.json`.
const FIELD: &str = "inputs";

/// The inputs of `app`, loaded with the manager roles `manager_roles`.
///
/// # Errors
/// A schema version that cannot be computed, or a package directory that cannot be read.
pub(crate) fn of_app(app: &App, manager_roles: &[String]) -> anyhow::Result<Value> {
    let mut packages = Vec::with_capacity(app.packages.len());
    for package in &app.packages {
        let files = match package.local_dir() {
            Some(dir) => Value::String(dir_digest(dir)?),
            None => Value::Null,
        };
        packages.push(json!({
            "name": package.name.as_str(),
            "version": package.manifest.version,
            "origin": package.origin.as_str(),
            "source": package.source_json(),
            "grants": package.grants,
            "files": files,
        }));
    }
    Ok(json!({
        "binary": env!("CARGO_PKG_VERSION"),
        "schemaVersion": crate::backend::schema_version_of(app)?,
        "managerRoles": manager_roles,
        "packages": packages,
    }))
}

/// Refuses the prebuilt directory `dir` for the org whose app is `app` (loaded with `manager_roles`) when its
/// `build.json` has no inputs or other inputs than [`of_app`] gives now (`prebuilt_mismatch`). A `build.json` that cannot
/// be read passes here: the load of the build refuses it with its own message.
///
/// # Errors
/// `prebuilt_mismatch`, with the parts that differ; a package directory that cannot be read.
pub(crate) fn check(dir: &Path, app: &App, manager_roles: &[String]) -> anyhow::Result<()> {
    let Some(manifest) = std::fs::read(dir.join("build.json")).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) else {
        return Ok(());
    };
    let Some(built) = manifest.get(FIELD) else {
        let message = format!(
            "the build in {} has no inputs: an org of a shard opens a build of `ferrobase build --data` of its own data directory",
            dir.display()
        );
        return Err(StartRefusal::new("prebuilt_mismatch", message).into());
    };
    let now = of_app(app, manager_roles)?;
    if *built == now {
        return Ok(());
    }
    let message = format!(
        "the build in {} was made from another set than the org has ({}): build the set of the org again with `ferrobase build --data`",
        dir.display(),
        differences(built, &now).join(", ")
    );
    Err(StartRefusal::new("prebuilt_mismatch", message).into())
}

/// The parts that differ between the inputs `built` and `now`: each top field by name, and each package by name.
fn differences(built: &Value, now: &Value) -> Vec<String> {
    let mut out: Vec<String> = ["binary", "schemaVersion", "managerRoles"]
        .into_iter()
        .filter(|field| built.get(field) != now.get(field))
        .map(str::to_string)
        .collect();
    let named = |inputs: &Value| -> Vec<(String, Value)> {
        inputs
            .get("packages")
            .and_then(Value::as_array)
            .map(|list| list.iter().map(|entry| (entry["name"].as_str().unwrap_or_default().to_string(), entry.clone())).collect())
            .unwrap_or_default()
    };
    let (old, new) = (named(built), named(now));
    for (name, entry) in &old {
        match new.iter().find(|(other, _)| other == name) {
            None => out.push(format!("package {name} is not in the set of the org")),
            Some((_, other)) if other != entry => out.push(format!("package {name} differs")),
            Some(_) => {}
        }
    }
    for (name, _) in new.iter().filter(|(name, _)| !old.iter().any(|(other, _)| other == name)) {
        out.push(format!("package {name} is not in the build"));
    }
    if out.is_empty() {
        out.push("the order of the packages".to_string());
    }
    out
}

/// A SHA-256 of the files below `dir`, in order of path: each relative path, then the bytes of a file or the target of a
/// link (a link is not followed).
///
/// # Errors
/// A file or a directory that cannot be read.
fn dir_digest(dir: &Path) -> anyhow::Result<String> {
    let mut hasher = Sha256::new();
    for entry in walkdir::WalkDir::new(dir).follow_links(false).sort_by_file_name() {
        let entry = entry.with_context(|| format!("cannot read the package directory {}", dir.display()))?;
        if entry.file_type().is_dir() {
            continue;
        }
        let relative = entry.path().strip_prefix(dir).unwrap_or(entry.path());
        let path = relative.to_string_lossy();
        hasher.update(u64::try_from(path.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(path.as_bytes());
        let bytes = if entry.file_type().is_symlink() {
            let target = std::fs::read_link(entry.path()).with_context(|| format!("cannot read the link {}", entry.path().display()))?;
            target.to_string_lossy().as_bytes().to_vec()
        } else {
            std::fs::read(entry.path()).with_context(|| format!("cannot read {}", entry.path().display()))?
        };
        hasher.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(data_encoding::HEXLOWER.encode(&hasher.finalize()))
}
