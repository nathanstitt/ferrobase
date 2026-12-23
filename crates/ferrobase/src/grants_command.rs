//! `ferrobase package grants`, `revoke` and `grant` (plan 4f, Task 7; rulings 13, 19, 26 and 38).
//!
//! [`show`] and [`change`] decide from one stored row and write nothing. [`change_offline`] is the change with no server:
//! it reads, decides and writes under the lock of the data directory and one `BEGIN IMMEDIATE` transaction. The change on a
//! running server is in `operation::live` (it holds the one-run mutex, writes the row and swaps the pool generation).
use std::path::Path;

use anyhow::Context as _;
use ferrobase_auth::settings::AuthSettings;
use ferrobase_data::{
    PackageRow, connection,
    grants::{Capability, Grants},
    packages::{rows_on, set_grants_on},
};
use ferrobase_packages::{
    grants::{GrantSpec, asked_of},
    manifest::CompiledManifest,
};
use rusqlite::{OpenFlags, TransactionBehavior};
use serde_json::{Value, json};

use crate::{migrate::database_file, operation::OpRefused};

/// A refusal of a grant change: its code is a public code (ruling 15).
pub type Refusal = OpRefused;

/// `revoke` or `grant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantChange {
    /// Takes the stored value of one capability away.
    Revoke,
    /// Gives the asked value of one capability.
    Grant,
}

/// The refusal for a name that no row has.
pub(crate) fn not_installed(name: &str) -> OpRefused {
    OpRefused::new("package_not_installed", format!("the package {name} is not installed"))
}

/// What the stored manifest of `row` asks.
fn asked_of_row(row: &PackageRow) -> anyhow::Result<Grants> {
    let manifest: CompiledManifest = serde_json::from_str(&row.manifest)
        .with_context(|| format!("the column manifest of the package {} is not a compiled manifest", row.name))?;
    Ok(asked_of(&manifest))
}

/// The stored grants of `row`.
fn stored_of_row(row: &PackageRow) -> anyhow::Result<Grants> {
    Grants::parse(&row.grants).with_context(|| format!("the column grants of the package {}", row.name))
}

/// Who gives the grants of `row`: the binary for a Rust package (checked first, ruling 26: a base-set Rust row has the
/// origin `app`), the app for a package of the app, else the operator.
fn granted_by(row: &PackageRow) -> &'static str {
    if row.kind == "rust" {
        "binary"
    } else if row.origin == "app" {
        "app"
    } else {
        "operator"
    }
}

/// The JSON of `package grants <name>` (ruling 13) from a row.
///
/// # Errors
/// A column of the row that does not read.
pub fn show(row: &PackageRow) -> anyhow::Result<Value> {
    Ok(json!({
        "package": row.name,
        "kind": row.kind,
        "origin": row.origin,
        "capabilities": serde_json::to_value(asked_of_row(row)?)?,
        "grants": serde_json::to_value(stored_of_row(row)?)?,
        "grantedBy": granted_by(row),
    }))
}

/// Checks a change against a row and gives the new stored grants. The refusals, in this order (ruling 26):
/// `capability_of_binary` (kind `rust`), `package_origin_app`, `capability_not_asked` (a grant of what the manifest does not
/// ask), `already_granted` (the stored grant covers the ask of that capability) and `not_granted` (a revoke of an empty
/// stored value; ruling 38), and for a grant of `sessions` `grant_invalid` (the ask breaks a role bound of `auth`, or
/// `auth` is `None`: only a grant of `sessions` reads it). Each comes before any write.
///
/// # Errors
/// The refusal.
pub fn change(row: &PackageRow, capability: Capability, kind: GrantChange, auth: Option<&AuthSettings>) -> Result<Grants, Refusal> {
    let name = capability.name();
    if row.kind == "rust" {
        return Err(OpRefused::new(
            "capability_of_binary",
            format!(
                "the package {} is a Rust package of the binary: its capabilities are those of its code, and no grant changes them",
                row.name
            ),
        ));
    }
    if row.origin == "app" {
        return Err(OpRefused::new(
            "package_origin_app",
            format!("the package {} is a package of the app: change `capabilities` in its manifest", row.name),
        ));
    }
    let unreadable = |error: anyhow::Error| OpRefused::new("plan_internal_error", format!("{error:#}"));
    let (asked, stored) = (asked_of_row(row).map_err(unreadable)?, stored_of_row(row).map_err(unreadable)?);
    match kind {
        GrantChange::Grant => {
            if !asked.asks(capability) {
                return Err(OpRefused::new(
                    "capability_not_asked",
                    format!("the manifest of the package {} does not ask for {name}", row.name),
                ));
            }
            if !stored.covers(&asked).contains(&capability) {
                return Err(OpRefused::new("already_granted", format!("the package {} has the grant {name} already", row.name)));
            }
            if capability == Capability::Sessions
                && let Some(sessions) = &asked.sessions
            {
                let problem = match auth {
                    Some(auth) => sessions.role_problem(&auth.roles, &auth.manager_roles, &auth.first_role),
                    None => Some("the auth settings that bound its roles are not known".to_string()),
                };
                if let Some(text) = problem {
                    return Err(OpRefused::with_detail("grant_invalid", format!("{}: {text}", row.name)));
                }
            }
            Ok(stored.with_from(&asked, capability))
        }
        GrantChange::Revoke => {
            if !stored.asks(capability) {
                return Err(OpRefused::new("not_granted", format!("the package {} has no grant {name}", row.name)));
            }
            Ok(stored.without(capability))
        }
    }
}

/// The grant in force for the stored grants `stored` of `row`: what the manifest asks and `stored` covers (ruling 4).
pub(crate) fn effective_of_row(row: &PackageRow, stored: &Grants) -> anyhow::Result<Grants> {
    Ok(Grants::effective(stored, &asked_of_row(row)?))
}

/// The answer of a change: the package, the capability and the stored grants after it.
pub(crate) fn answer(spec: &GrantSpec, grants: &Grants) -> anyhow::Result<Value> {
    Ok(json!({ "package": spec.package, "capability": spec.capability.name(), "grants": serde_json::to_value(grants)? }))
}

/// The auth settings of the data directory `data` as a start reads them (its settings file, `.env` and the environment;
/// the command has no app, so a key of the app's `package.json` is not read: the next start checks the bounds again).
fn dir_auth(data: &Path) -> anyhow::Result<AuthSettings> {
    let registry = crate::serve_settings::registry()?;
    // The auth settings need a public URL; no answer of this command has one.
    let flags = vec![("http.publicUrl".to_string(), "http://127.0.0.1:1".to_string())];
    let start = crate::AuthStart { flags, ..crate::AuthStart::default() };
    let (auth, _) = crate::load_auth_settings_of(None, data, None, &start, &registry)?;
    Ok(auth)
}

/// With no server: the data-directory lock, `BEGIN IMMEDIATE`, `rows_on`, `change`, `set_grants_on`, `COMMIT`. The next
/// start applies the new row. It blocks: the caller runs it off the async workers.
///
/// # Errors
/// A refusal (an [`OpRefused`] in the error: nothing was written), a data directory that another process holds, and a
/// database that cannot be written.
pub fn change_offline(data: &Path, spec: &GrantSpec, kind: GrantChange) -> anyhow::Result<Value> {
    let _lock = crate::lock_data_dir(data)?;
    // Only a grant of `sessions` reads the settings: a revoke must not fail on a settings file that does not read.
    let auth = if kind == GrantChange::Grant && spec.capability == Capability::Sessions { Some(dir_auth(data)?) } else { None };
    let file = database_file(data)?;
    let mut conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to write", file.display()))?;
    // The row is read and written under one hold: no other writer runs between the check and the write.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let rows = rows_on(&tx).with_context(|| format!("cannot read the installed packages of {}", file.display()))?;
    let row = rows.iter().find(|row| row.name == spec.package).ok_or_else(|| not_installed(&spec.package))?;
    let grants = change(row, spec.capability, kind, auth.as_ref())?;
    if !set_grants_on(&tx, &spec.package, &grants.to_json(), crate::operation::steps::now_ms())? {
        return Err(not_installed(&spec.package).into());
    }
    tx.commit()?;
    answer(spec, &grants)
}
