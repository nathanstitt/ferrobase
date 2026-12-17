//! `ferrobase package list` and `ferrobase package check` (spec 17.1, ruling 20 of plan 4a-1).
use std::{collections::BTreeSet, path::Path};

use anyhow::Context;
use ferrobase_data::{PackageRow, connection, packages::rows_on};
use ferrobase_packages::{manifest::ManifestError, set::SetCheckFailed};
use rusqlite::OpenFlags;
use serde_json::{Value, json};

use crate::{
    app::{Package, PackageLoadFailed, base_set},
    migrate::{Outcome, database_file},
};

/// One line of the failures of a check: what a script reads as `{code, package, message}`.
struct Failure {
    code: &'static str,
    package: String,
    message: String,
}

/// `ferrobase package list --data <dir> [--json]`: the rows of `_packages`. It opens the database read-only and takes no
/// lock, so it runs beside a server; it never creates the database.
///
/// # Errors
/// A data directory with no database, and a database that cannot be read.
pub fn list(data: &Path, json: bool) -> anyhow::Result<Outcome> {
    let file = database_file(data)?;
    let conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to read", file.display()))?;
    let rows = rows_on(&conn).with_context(|| format!("cannot read the installed packages of {}", file.display()))?;
    let stdout = if json { document(&list_json(&rows)?) } else { list_text(&rows) };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// One line for each row: `name  kind  origin  version  source`.
fn list_text(rows: &[PackageRow]) -> String {
    if rows.is_empty() {
        return "no packages recorded\n".to_string();
    }
    let mut text = String::new();
    for row in rows {
        let line = format!("{}  {}  {}  {}  {}", row.name, row.kind, row.origin, row.version, row.source);
        text.push_str(&ferrobase_build::printable(&line));
        text.push('\n');
    }
    text
}

fn list_json(rows: &[PackageRow]) -> anyhow::Result<Value> {
    let mut packages = Vec::with_capacity(rows.len());
    for row in rows {
        let parse = |column: &str, text: &str| {
            serde_json::from_str::<Value>(text).with_context(|| format!("the column {column} of the package {} is not JSON", row.name))
        };
        packages.push(json!({
            "name": row.name,
            "kind": row.kind,
            "origin": row.origin,
            "version": row.version,
            "source": parse("source", &row.source)?,
            "grants": parse("grants", &row.grants)?,
        }));
    }
    Ok(json!({ "packages": packages }))
}

/// `ferrobase package check --app <dir> [--json]`: the base set (manifests, set check, order) with no database. Exit 0
/// prints the order; exit 1 prints each failure with its code.
///
/// # Errors
/// An app directory that is not there, and a failure that is not a failure of the set (a file that cannot be read).
pub async fn check(app: &Path, json: bool) -> anyhow::Result<Outcome> {
    let rust = crate::rust_packages::compiled_in()?;
    match base_set(app, &mut BTreeSet::new(), &rust).await {
        Ok(packages) => {
            let order: Vec<&str> = packages.iter().map(|package| package.name.as_str()).collect();
            let kinds: Vec<Value> = packages
                .iter()
                .map(|package| json!({ "name": package.name.as_str(), "kind": manifest_kind(package), "source": source_of(package) }))
                .collect();
            let stdout = if json {
                document(&json!({ "status": "ok", "order": order, "packages": kinds }))
            } else if order.is_empty() {
                "order: (no packages)\n".to_string()
            } else {
                let mut text = format!("order: {}\n", order.join(", "));
                for package in &packages {
                    text.push_str(&format!("{}  {}  {}\n", package.name, manifest_kind(package), source_of(package)));
                }
                text
            };
            Ok(Outcome { code: 0, stdout, stderr: String::new() })
        }
        Err(error) => {
            let Some(failures) = failures_of(&error) else { return Err(error) };
            Ok(failed(&failures, json))
        }
    }
}

/// `js` or `rust`.
fn manifest_kind(package: &Package) -> &'static str {
    if package.rust().is_some() { "rust" } else { "js" }
}

/// Where the code of the package comes from, as `_packages.source` has it.
fn source_of(package: &Package) -> Value {
    match package.rust() {
        Some(rust) => json!({ "builtin": rust.decl().crate_name }),
        None => json!({ "local": format!("packages/{}", package.name) }),
    }
}

/// The failures that the typed errors of `base_set` hold, in their order; `None` for any other error.
fn failures_of(error: &anyhow::Error) -> Option<Vec<Failure>> {
    if let Some(set) = error.downcast_ref::<SetCheckFailed>() {
        return Some(
            set.0
                .iter()
                .map(|failure| Failure { code: failure.code, package: failure.package.clone(), message: failure.message.clone() })
                .collect(),
        );
    }
    if let Some(load) = error.downcast_ref::<PackageLoadFailed>() {
        return Some(load.0.iter().map(manifest_failure).collect());
    }
    error.downcast_ref::<ManifestError>().map(|manifest| vec![manifest_failure(manifest)])
}

fn manifest_failure(error: &ManifestError) -> Failure {
    let place = if error.field.is_empty() { error.file.clone() } else { format!("{}, field \"{}\"", error.file, error.field) };
    Failure { code: error.code, package: error.package.clone(), message: format!("{place}: {}", error.message) }
}

fn failed(failures: &[Failure], json: bool) -> Outcome {
    if json {
        let failures: Vec<Value> = failures.iter().map(|f| json!({ "code": f.code, "package": f.package, "message": f.message })).collect();
        return Outcome { code: 1, stdout: document(&json!({ "status": "error", "failures": failures })), stderr: String::new() };
    }
    let mut stderr = String::new();
    for failure in failures {
        let line = format!("{} ({}): {}", failure.code, failure.package, failure.message);
        stderr.push_str(&ferrobase_build::printable(&line));
        stderr.push('\n');
    }
    Outcome { code: 1, stdout: String::new(), stderr }
}

fn document(value: &Value) -> String {
    format!("{value}\n")
}
