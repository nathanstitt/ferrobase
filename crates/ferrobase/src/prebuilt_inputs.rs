//! The inputs of a build of `ferrobase build --data` (plan 9-1, Task 9; ruling 2b): what the build of a package set of a
//! data directory was made from. `build.json` records them (`inputs`), and the open of an org of a shard computes them
//! again from the org's own set and layers and refuses a build whose inputs differ (`prebuilt_mismatch`). A supervisor can
//! use them as the key of a build that orgs with the same set share.
//!
//! The inputs: the version of the binary (its Rust packages are compiled in), the schema version and the manager roles
//! (the schema version is a define of the client code), and for each package of the set, in load order, its name,
//! version, origin, source and grants, and a SHA-256 of the files of its directory (a JS package), so that a local
//! directory whose files changed with no new version is another set. Also the parts of the bundle that come from outside
//! the package directories: a SHA-256 of the public env values (`FERROBASE_PUBLIC_*`, which the client code holds), and the
//! rows of the npm lock of the data directory (name, version and integrity of each npm package, the dependencies that the
//! server code of an npm package bundles included).
use std::path::Path;

use anyhow::Context as _;
use ferrobase_data::package_lock::LockRow;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::{StartRefusal, app::App};

/// The name of the field of the inputs in `build.json`.
const FIELD: &str = "inputs";

/// What the inputs read beside the app: the layers and the data directory of the org.
pub(crate) struct Beside<'a> {
    /// The manager roles that the app was loaded with.
    pub(crate) manager_roles: &'a [String],
    /// The public env values of the layers of the org ([`crate::public_env`]).
    pub(crate) public_env: &'a ferrobase_build::BuildEnv,
    /// The data directory, whose `_package_lock` is read.
    pub(crate) data: &'a Path,
}

/// The inputs of `app` with the layers and the data directory of `beside`.
///
/// # Errors
/// A schema version that cannot be computed, a package directory or a database that cannot be read.
pub(crate) fn of_app(app: &App, beside: &Beside<'_>) -> anyhow::Result<Value> {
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
        "managerRoles": beside.manager_roles,
        "publicEnv": public_env_digest(beside.public_env),
        "npmLock": lock_entries(&lock_rows(beside.data)?),
        "packages": packages,
    }))
}

/// A SHA-256 of the public env values: each name and value, in order of name, each with its length. The values are not
/// written as text: `build.json` stays free of them.
fn public_env_digest(env: &ferrobase_build::BuildEnv) -> String {
    let mut hasher = Sha256::new();
    for (name, value) in env {
        for text in [name, value] {
            hasher.update(u64::try_from(text.len()).unwrap_or(u64::MAX).to_le_bytes());
            hasher.update(text.as_bytes());
        }
    }
    data_encoding::HEXLOWER.encode(&hasher.finalize())
}

/// The rows of `_package_lock` of `data`, in order of name and version; none with no database or no table.
///
/// # Errors
/// A database that cannot be read.
fn lock_rows(data: &Path) -> anyhow::Result<Vec<LockRow>> {
    use crate::operation::record::{has_table, read_only};
    let Some(conn) = read_only(data)? else { return Ok(Vec::new()) };
    if !has_table(&conn, "_package_lock")? {
        return Ok(Vec::new());
    }
    Ok(ferrobase_data::package_lock::lock_rows_on(&conn)?)
}

/// The name, the version and the integrity of each lock row, in the order of `rows`.
fn lock_entries(rows: &[LockRow]) -> Value {
    rows.iter().map(|row| json!({ "name": row.name, "version": row.version, "integrity": row.integrity })).collect()
}

/// Refuses the prebuilt directory `dir` for the org whose app is `app` (with the layers and the data directory of
/// `beside`) when its `build.json` has no inputs or other inputs than [`of_app`] gives now (`prebuilt_mismatch`). A
/// `build.json` that cannot be read passes here: the load of the build refuses it with its own message.
///
/// # Errors
/// `prebuilt_mismatch`, with the parts that differ; a package directory or a database that cannot be read.
pub(crate) fn check(dir: &Path, app: &App, beside: &Beside<'_>) -> anyhow::Result<()> {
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
    let now = of_app(app, beside)?;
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
    let mut out: Vec<String> = ["binary", "schemaVersion", "managerRoles", "publicEnv", "npmLock"]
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, version: &str, integrity: &str) -> LockRow {
        LockRow {
            name: name.to_string(),
            version: version.to_string(),
            integrity: integrity.to_string(),
            resolved: format!("http://127.0.0.1:1/{name}-{version}.tgz"),
            package: None,
            dependencies: "{}".to_string(),
            peers: "{}".to_string(),
            optional: false,
            os: Vec::new(),
            cpu: Vec::new(),
            libc: Vec::new(),
        }
    }

    /// A lock row with another version or another integrity gives other inputs, and `differences` names `npmLock`; the
    /// twin: equal rows give equal entries.
    #[test]
    fn another_lock_row_is_another_set() {
        let base = [row("crm", "1.1.0", "sha512-a"), row("debug", "4.0.0", "sha512-b")];
        let inputs = |rows: &[LockRow]| json!({ "npmLock": lock_entries(rows), "packages": [] });
        assert_eq!(inputs(&base), inputs(&base.clone()), "the twin: equal rows");
        let version = [row("crm", "1.1.0", "sha512-a"), row("debug", "4.0.1", "sha512-b")];
        let integrity = [row("crm", "1.1.0", "sha512-a"), row("debug", "4.0.0", "sha512-c")];
        for other in [&version, &integrity] {
            assert_ne!(inputs(&base), inputs(other), "{other:?}");
            assert_eq!(differences(&inputs(&base), &inputs(other)), ["npmLock"]);
        }
    }

    /// Another public value, another name or one more value gives another digest; the twin: equal values give the same.
    #[test]
    fn another_public_value_is_another_digest() {
        let env = |pairs: &[(&str, &str)]| -> ferrobase_build::BuildEnv {
            pairs.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect()
        };
        let base = public_env_digest(&env(&[("FERROBASE_PUBLIC_A", "1")]));
        assert_eq!(base, public_env_digest(&env(&[("FERROBASE_PUBLIC_A", "1")])), "the twin: equal values");
        for other in
            [&[("FERROBASE_PUBLIC_A", "2")][..], &[("FERROBASE_PUBLIC_B", "1")], &[("FERROBASE_PUBLIC_A", "1"), ("FERROBASE_PUBLIC_B", "")]]
        {
            assert_ne!(base, public_env_digest(&env(other)), "{other:?}");
        }
    }
}
