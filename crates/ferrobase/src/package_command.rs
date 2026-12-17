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
    rust_runtime::PackageState,
};

/// One line of the failures of a check: what a script reads as `{code, package, message}`.
struct Failure {
    code: &'static str,
    package: String,
    message: String,
}

/// `ferrobase package list --data <dir> [--json]`: the rows of `_packages`, with the state of each Rust package (ruling 23).
/// A server that runs on `data` gives the rows and the state that it decided (`stateSource` is `server`); with no server
/// the command opens the database read-only, takes no lock and computes the state from the env, the `.env` file, the
/// configuration file and the stored secrets (`stateSource` is `offline`). It never creates the database.
///
/// # Errors
/// A data directory with no database, a database that cannot be read, and an answer of the server that is not a list.
pub async fn list(data: &Path, json: bool) -> anyhow::Result<Outcome> {
    let packages = match from_server(data).await? {
        Some(packages) => packages,
        None => offline_rows(data)?,
    };
    let stdout = if json { document(&json!({ "packages": packages })) } else { list_text(&packages) };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// The rows that the server on `data` answers, or `None` when no server runs or the server has no `package.list` (a `dev`
/// server starts its Rust packages after it sets its ops).
async fn from_server(data: &Path) -> anyhow::Result<Option<Vec<Value>>> {
    let Some(stream) = ferrobase_auth::control::reach_socket(data).map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?
    else {
        return Ok(None);
    };
    let request = json!({"v": ferrobase_auth::control::VERSION, "op": "package.list", "args": {}});
    let answer =
        ferrobase_auth::control::call(stream, &request).await.map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
    if answer["ok"] == true {
        let packages = answer["result"]["packages"].as_array().context("the server did not answer a list of packages")?;
        return Ok(Some(packages.clone()));
    }
    if answer["error"]["code"] == "unknown_op" {
        return Ok(None);
    }
    anyhow::bail!("the server refused package.list: {}", answer["error"]["message"].as_str().unwrap_or("no message"))
}

/// The rows of the database of `data`, read with no lock, and the state of each Rust row computed here.
fn offline_rows(data: &Path) -> anyhow::Result<Vec<Value>> {
    let file = database_file(data)?;
    let conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to read", file.display()))?;
    let rows = rows_on(&conn).with_context(|| format!("cannot read the installed packages of {}", file.display()))?;
    let rust: Vec<&str> = rows.iter().filter(|row| row.kind == "rust").map(|row| row.name.as_str()).collect();
    let states = crate::rust_runtime::offline_states(data, &rust)?;
    rows_json(&rows, &states, "offline")
}

/// One line for each row: `name  kind  origin  version  source`, and for a Rust package its state and the keys that it
/// misses.
fn list_text(packages: &[Value]) -> String {
    if packages.is_empty() {
        return "no packages recorded\n".to_string();
    }
    let mut text = String::new();
    for package in packages {
        let field = |name: &str| package[name].as_str().unwrap_or_default().to_owned();
        let mut line = format!("{}  {}  {}  {}  {}", field("name"), field("kind"), field("origin"), field("version"), package["source"]);
        if let Some(state) = package["state"].as_str() {
            line.push_str(&format!("  {state}"));
            let missing: Vec<&str> = package["missing"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if !missing.is_empty() {
                line.push_str(&format!("  (no value for {})", missing.join(", ")));
            }
        }
        text.push_str(&ferrobase_build::printable(&line));
        text.push('\n');
    }
    text
}

/// The JSON of each row of `_packages`, with the `state` of a Rust package in `states` (`null` for another row), its
/// `missing` keys, and `stateSource`: `server` or `offline`.
///
/// # Errors
/// A column that is not JSON.
pub fn rows_json(rows: &[PackageRow], states: &[PackageState], source: &str) -> anyhow::Result<Vec<Value>> {
    let mut packages = Vec::with_capacity(rows.len());
    for row in rows {
        let parse = |column: &str, text: &str| {
            serde_json::from_str::<Value>(text).with_context(|| format!("the column {column} of the package {} is not JSON", row.name))
        };
        let state = states.iter().find(|state| state.package == row.name);
        packages.push(json!({
            "name": row.name,
            "kind": row.kind,
            "origin": row.origin,
            "version": row.version,
            "source": parse("source", &row.source)?,
            "grants": parse("grants", &row.grants)?,
            "state": state.map(|state| state.state),
            "missing": state.map_or_else(Vec::new, |state| state.missing.clone()),
            "stateSource": source,
        }));
    }
    Ok(packages)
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
