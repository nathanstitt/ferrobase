//! The registry `ferrobase.audit` of the core (design `docs/specs/2026-12-22-audit-core-design.md`, section 3.2): a JS
//! package registers a collection of its own for the audit log with
//! `registries.provide('ferrobase.audit', { collection, fields, redact, parent, readers })`. The value check here sees the shape only;
//! the checks against the schema run after the registrations of a load (`Registrations::check_with`), so a refused entry
//! refuses the bundle before a swap. The follower ([`follow`]) gives the entries of each new generation to the writer
//! (`Database::install_audit`).
use std::sync::{Arc, Weak};
use std::time::Duration;

use ferrobase_data::{AuditInstall, AuditReaders, AuditRegistration, Database, DbError, PackageName};
use serde_json::Value;
use tokio::sync::watch;

use crate::Pool;
use crate::registries::{Cardinality, RegistryDecl, RegistryError, RegistryForm, ValueFault};

/// The name of the registry.
pub const AUDIT_REGISTRY: &str = "ferrobase.audit";

/// The declaration of the registry, which the embedder puts in the catalogue before the registries of the Rust
/// packages. `max_entries` counts the entries of all JS packages of a bundle.
pub const AUDIT_DECL: RegistryDecl = RegistryDecl {
    name: AUDIT_REGISTRY,
    form: RegistryForm::Data,
    cardinality: Cardinality::Many,
    check: check_value,
    limit: Duration::ZERO,
    max_entries: 64,
    failure: "a refused entry refuses the bundle at load (audit_registration)",
};

/// The members of a value.
const MEMBERS: [&str; 5] = ["collection", "fields", "redact", "parent", "readers"];

/// The shape of a value: `{ collection: string, fields: string[], redact?: string[], parent?: string, readers?: 'rule' |
/// 'managers' }`, with no other member. `redact` is empty and `readers` is `rule` when it is not given.
fn check_value(value: &Value) -> Result<(), ValueFault> {
    let Value::Object(members) = value else {
        return Err(ValueFault::new("$", "is not an object with collection, fields, redact, parent and readers"));
    };
    if let Some(other) = members.keys().find(|key| !MEMBERS.contains(&key.as_str())) {
        return Err(ValueFault::new(format!("$.{other}"), "is not a member: an entry has collection, fields, redact, parent and readers"));
    }
    match members.get("redact") {
        None => {}
        Some(Value::Array(redact)) => {
            if let Some(index) = redact.iter().position(|field| !field.is_string()) {
                return Err(ValueFault::new(format!("$.redact[{index}]"), "is not a text"));
            }
        }
        Some(_) => return Err(ValueFault::new("$.redact", "is not a list")),
    }
    match members.get("readers") {
        None => {}
        Some(Value::String(text)) if AuditReaders::parse(text).is_some() => {}
        Some(_) => return Err(ValueFault::new("$.readers", "is not 'rule' or 'managers'")),
    }
    match members.get("collection") {
        None => return Err(ValueFault::new("$.collection", "is missing")),
        Some(Value::String(_)) => {}
        Some(_) => return Err(ValueFault::new("$.collection", "is not a text")),
    }
    let fields = match members.get("fields") {
        None => return Err(ValueFault::new("$.fields", "is missing")),
        Some(Value::Array(fields)) => fields,
        Some(_) => return Err(ValueFault::new("$.fields", "is not a list")),
    };
    if let Some(index) = fields.iter().position(|field| !field.is_string()) {
        return Err(ValueFault::new(format!("$.fields[{index}]"), "is not a text"));
    }
    match members.get("parent") {
        None | Some(Value::String(_)) => Ok(()),
        Some(_) => Err(ValueFault::new("$.parent", "is not a text")),
    }
}

/// The registration of the value `value` of `package`, after its shape check. `None` for a value of another shape.
pub(crate) fn registration_of(package: &PackageName, value: &Value) -> Option<AuditRegistration> {
    let text = |value: &Value| value.as_str().map(str::to_string);
    let fields = value.get("fields")?.as_array()?.iter().map(text).collect::<Option<Vec<_>>>()?;
    let redact = match value.get("redact") {
        None => Vec::new(),
        Some(redact) => redact.as_array()?.iter().map(text).collect::<Option<Vec<_>>>()?,
    };
    let parent = match value.get("parent") {
        None => None,
        Some(parent) => Some(text(parent)?),
    };
    let readers = match value.get("readers") {
        None => AuditReaders::Rule,
        Some(readers) => AuditReaders::parse(readers.as_str()?)?,
    };
    Some(AuditRegistration { package: package.clone(), collection: text(value.get("collection")?)?, fields, redact, parent, readers })
}

/// The entries of the registry in the current generation of `pool`: none when its catalogue does not declare it.
///
/// # Errors
///
/// `registry_form` when the catalogue declares the name as a function registry.
pub fn provided(pool: &Pool) -> Result<Vec<AuditRegistration>, RegistryError> {
    let values = match pool.registry_data(AUDIT_REGISTRY) {
        Ok(values) => values,
        Err(RegistryError::Unknown(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    Ok(values.iter().filter_map(|entry| registration_of(&entry.package, &entry.value)).collect())
}

/// Gives the entries of the current generation of `pool` to the writer of `database`: each batch after the answer
/// records them. `stamp` is the number of the live generation that serves `pool`; the writer ignores an install older
/// than its set (`AuditInstall::Stale`), and an install after its orderly stop changes nothing (`AuditInstall::Stopped`,
/// `Database::install_audit`). It blocks on the writer.
///
/// # Errors
///
/// `registry_form` as for [`provided`]; `audit_registration` when the writer refuses an entry (its schema changed since
/// the load); `server_busy` when the writer died.
pub fn install(pool: &Pool, database: &Database, stamp: u64) -> Result<AuditInstall, DbError> {
    let provided = provided(pool).map_err(|error| DbError { code: error.code(), message: error.to_string(), field: None, reason: None })?;
    database.install_audit(provided, stamp)
}

/// The follower of the swaps of the server code: after each change of its watch, it installs the entries of the current
/// pool.
pub struct AuditFollower {
    installs: watch::Receiver<u64>,
}

impl AuditFollower {
    /// A watch of the count of the installs that the follower ran (a failed install counts too: it is logged).
    #[must_use]
    pub fn installs(&self) -> watch::Receiver<u64> {
        self.installs.clone()
    }
}

/// The number of the current live generation and its pool, read together, or `None` when the server stops.
pub type CurrentPool = Arc<dyn Fn() -> Option<(u64, Arc<Pool>)> + Send + Sync>;

/// Starts the follower on the current tokio runtime: after each change of `swaps` (a swap of the server code, or of the
/// pool), it installs the entries of the pool of `pool()` on the writer of `database`, with the number of its
/// generation as the stamp. Between a swap and its install, a batch records the old set (plan risk R3). An install that
/// an operation made old before the writer ran it changes nothing (`audit_install_stale`, debug). The task ends when
/// `swaps` ends, `pool()` gives `None`, the database is gone, or an install finds the writer stopped in order
/// (`audit_install_after_stop`, info: the server stops, and nothing is lost).
///
/// # Errors
///
/// `server_error` when no tokio runtime runs.
pub fn follow(pool: CurrentPool, mut swaps: watch::Receiver<u64>, database: Weak<Database>) -> Result<AuditFollower, DbError> {
    let handle = tokio::runtime::Handle::try_current().map_err(|error| DbError {
        code: "server_error",
        message: format!("the follower of the audit entries needs a tokio runtime: {error}"),
        field: None,
        reason: None,
    })?;
    let (sender, installs) = watch::channel(0_u64);
    let context = crate::TraceContext::capture();
    let task = async move {
        while swaps.changed().await.is_ok() {
            let (Some((stamp, pool)), Some(database)) = (pool(), database.upgrade()) else { return };
            let context = crate::TraceContext::capture();
            let installed = ferrobase_log::spawn_blocking(move || context.run(|| install(&pool, &database, stamp))).await;
            match installed {
                Ok(Ok(AuditInstall::Stale)) => {
                    tracing::debug!(
                        event = "audit_install_stale",
                        stamp,
                        "audit_install_stale: a newer generation installed its audit entries first; its set stays"
                    );
                }
                Ok(Ok(AuditInstall::Installed)) => {
                    tracing::info!(
                        event = "audit_installed",
                        "audit_installed: the writer records the audit entries of the current server code"
                    );
                }
                // The server stops (a swap can come just before its stop): no later batch reads a set, and no later
                // install can run, so the follower ends.
                Ok(Ok(AuditInstall::Stopped)) => {
                    tracing::info!(
                        event = "audit_install_after_stop",
                        stamp,
                        "audit_install_after_stop: the writer stopped before the install; no batch records audit entries any more"
                    );
                    sender.send_modify(|count| *count += 1);
                    return;
                }
                Ok(Err(error)) => {
                    tracing::error!(event = "audit_install_failed", code = error.code, error = %error.message, "audit_install_failed: the audit entries of the new server code were not installed; the old set stays");
                }
                Err(error) => {
                    tracing::error!(event = "audit_install_failed", error = %error, "audit_install_failed: the install of the audit entries did not end");
                }
            }
            sender.send_modify(|count| *count += 1);
        }
    };
    drop(ferrobase_log::spawn_on(&handle, crate::TraceContext::instrument(&context, task)));
    Ok(AuditFollower { installs })
}
