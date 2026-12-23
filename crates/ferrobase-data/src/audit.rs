//! The record audit log (design `docs/specs/2026-12-22-audit-core-design.md`): the collections that packages register
//! ([`AuditSet`]), and the rows of the core collection `audit` that each commit writes for them, in its own transaction.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicU64;

use rusqlite::Connection;

use crate::{
    database::{Feed, WriteError, write_storage},
    expr::Expr,
    names::{CollectionName, PackageName},
    rule::RowRule,
    scalar::{Row, Value},
    schema::{Field, FieldType, Schema},
    seed::SeedSource,
    session::{Operation, Origin, RecordChange},
};

/// The code of a refused registration of the audit log.
pub const AUDIT_REGISTRATION: &str = "audit_registration";

/// The most fields of one registration.
pub const MAX_AUDIT_FIELDS: usize = 64;

/// The columns of a row that a registration cannot name: they are not values of the record.
const SYSTEM_COLUMNS: [&str; 4] = ["id", "_seq", "_version", "_doc"];

/// One registration of the audit log, as a package gives it: a Rust `AuditDecl`, or a JS entry of the registry
/// `ferrobase.audit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRegistration {
    /// The package that gives the registration.
    pub package: PackageName,
    /// The short name of a collection of `package`.
    pub collection: String,
    /// The fields to record, in order.
    pub fields: Vec<String>,
    /// A required relation field of the collection, or `None`.
    pub parent: Option<String>,
}

/// A refused registration of the audit log (`audit_registration`), with the reason. A name that server code gave is in
/// the reason with its control characters escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("audit_registration: {reason}")]
pub struct AuditRegistrationError {
    /// Why the registration is refused.
    pub reason: String,
}

impl AuditRegistrationError {
    /// The code: `audit_registration`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        AUDIT_REGISTRATION
    }
}

/// Who made a change, as an audit row records it in `actor_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    /// A user: a client write, and the server code that acts for its caller.
    User,
    /// Server code that acts for no user.
    System,
    /// The control socket (`ferrobase auth`).
    Cli,
    /// A job or a cron run.
    Job,
}

impl ActorKind {
    /// The stored name: `user`, `system`, `cli` or `job`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::User => "user",
            ActorKind::System => "system",
            ActorKind::Cli => "cli",
            ActorKind::Job => "job",
        }
    }
}

/// The actor of a commit: its kind, and the user id for [`ActorKind::User`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditActor {
    /// The kind.
    pub kind: ActorKind,
    /// The user id for `User`; `None` otherwise.
    pub user: Option<String>,
    /// True when server code named the user (`Origin::actor`): the commit checks it against `users`.
    pub named: bool,
}

impl AuditActor {
    /// The actor of a write of `origin`: the user that server code named (`Origin::actor`), else the caller, else the
    /// kind of the origin (`Origin::kind`; `user` with no id is `system`). An impersonated write has the target as its
    /// caller, so it records the target.
    #[must_use]
    pub fn of(origin: &Origin) -> AuditActor {
        if let Some(actor) = &origin.actor {
            return AuditActor { kind: ActorKind::User, user: Some(actor.as_str().to_string()), named: true };
        }
        match (&origin.caller, origin.kind) {
            (Some(caller), _) => AuditActor { kind: ActorKind::User, user: Some(caller.id.as_str().to_string()), named: false },
            (None, ActorKind::User) => AuditActor { kind: ActorKind::System, user: None, named: false },
            (None, kind) => AuditActor { kind, user: None, named: false },
        }
    }
}

/// Refuses a commit whose actor server code named (`Origin::actor`) when `users` has no row with its id, or the row is
/// disabled: `unknown_actor`. It runs in the write transaction, so a disable that commits first is seen.
pub(crate) fn check_actor(conn: &Connection, actor: &AuditActor) -> Result<(), WriteError> {
    let (true, Some(id)) = (actor.named, &actor.user) else {
        return Ok(());
    };
    let disabled: Option<bool> = conn
        .query_row("SELECT disabled FROM users WHERE id = ?1", [id], |row| row.get(0))
        .map(Some)
        .or_else(|error| if error == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(error) })
        .map_err(write_storage)?;
    match disabled {
        Some(false) => Ok(()),
        _ => Err(WriteError::UnknownActor(id.clone())),
    }
}

/// The short name of the built-in collection of the audit log.
pub const AUDIT_COLLECTION: &str = "audit";

/// True when `name` is the built-in collection `audit`.
#[must_use]
pub fn is_audit(name: &CollectionName) -> bool {
    name.package().is_none() && name.short() == AUDIT_COLLECTION
}

/// The most bytes of the JSON text of one recorded value. A longer value is stored as `{"_truncated": <bytes>}`.
pub const MAX_VALUE_BYTES: usize = 1024;

/// The statement that writes one audit row. The table is the core collection `audit`: a constant, never a value. It
/// leaves `_seq` and `_version` to their defaults: the stamping pass of the commit sets both, as for any raw insert.
const INSERT: &str = "INSERT INTO \"audit\" (\"id\", \"at\", \"op\", \"collection\", \"record\", \"parent\", \"actor_kind\", \"actor\", \
                      \"changes\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";

/// What the audit log records of one registered collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    /// The fields to record, in the order of the registration.
    pub fields: Vec<String>,
    /// The relation field whose value each row keeps in `parent`; `None`: no parent.
    pub parent: Option<String>,
}

/// The collections that the audit log records, by collection address. A plain value: the loader of the app builds it
/// from the registrations, and a test builds it directly. It changes only with the schema that holds it.
///
/// It has two parts: the declared entries (the `AuditDecl`s of the Rust packages, which the loader of the app gives) and
/// the provided entries (the JS entries of the registry `ferrobase.audit` of the current server code). A swap of the
/// server code replaces the provided part only ([`Schema::audit_with`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditSet {
    entries: BTreeMap<CollectionName, AuditEntry>,
    /// The collections of `entries` that a JS entry registered.
    provided: BTreeSet<CollectionName>,
    /// The number of the live generation whose server code gave the provided part (0: the first generation). The writer
    /// refuses to replace the set with a provided part of an older generation ([`Database::install_audit`]).
    ///
    /// [`Database::install_audit`]: crate::Database::install_audit
    stamp: u64,
}

impl AuditSet {
    /// The declared set of `entries`. A second entry of one collection replaces the first; the checks of a registration
    /// ([`AuditSet::checked`]) refuse two entries of one collection.
    #[must_use]
    pub fn new(entries: impl IntoIterator<Item = (CollectionName, AuditEntry)>) -> AuditSet {
        AuditSet { entries: entries.into_iter().collect(), provided: BTreeSet::new(), stamp: 0 }
    }

    /// The number of the live generation whose server code gave the provided part (0 for a set with no install).
    #[must_use]
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    /// The declared set of `registrations`, each checked against `schema` (the merged schema of the app).
    ///
    /// # Errors
    ///
    /// `audit_registration` for the first registration that [`AuditSet::add`] refuses.
    pub fn checked(schema: &Schema, registrations: &[AuditRegistration]) -> Result<AuditSet, AuditRegistrationError> {
        let mut set = AuditSet::default();
        for registration in registrations {
            set.add(schema, registration, false)?;
        }
        Ok(set)
    }

    /// Adds `registration`, checked against `schema`: a provided entry when `provided`, else a declared one.
    ///
    /// # Errors
    ///
    /// `audit_registration` when the collection is not a collection of the package (no built-in collection), it is in
    /// the set already, a field is not a field of the collection, is a system column, has a field read rule or is given
    /// two times, the count of the fields is not 1 to 64, or `parent` is not a required relation field into a collection
    /// of the package or a built-in one. A `parent` is refused too when each signed-in user reads its target (the read
    /// rule `{}`) and the collection has a narrower read rule: after a delete, each user would read the history of a
    /// record that the user could not read.
    pub fn add(&mut self, schema: &Schema, registration: &AuditRegistration, provided: bool) -> Result<(), AuditRegistrationError> {
        let (collection, entry) = check_registration(schema, registration)?;
        if self.entries.contains_key(&collection) {
            return Err(AuditRegistrationError { reason: format!("the collection {collection} is registered two times") });
        }
        if provided {
            self.provided.insert(collection.clone());
        }
        self.entries.insert(collection, entry);
        Ok(())
    }

    /// The declared part: the set with no provided entry.
    #[must_use]
    pub fn declared(&self) -> AuditSet {
        let entries = self.entries.iter().filter(|(name, _)| !self.provided.contains(*name));
        AuditSet { entries: entries.map(|(name, entry)| (name.clone(), entry.clone())).collect(), provided: BTreeSet::new(), stamp: 0 }
    }

    /// The entry of `collection`, when the audit log records it.
    #[must_use]
    pub fn get(&self, collection: &CollectionName) -> Option<&AuditEntry> {
        self.entries.get(collection)
    }

    /// True when both sets record the same collections with the same entries (the stamp and the parts do not count): the
    /// read rule of `audit` allows the same rows under both.
    #[must_use]
    pub fn same_entries(&self, other: &AuditSet) -> bool {
        self.entries == other.entries
    }

    /// True when the audit log records no collection.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Each registered collection with its entry, in address order.
    pub fn iter(&self) -> impl Iterator<Item = (&CollectionName, &AuditEntry)> {
        self.entries.iter()
    }
}

impl Schema {
    /// The audit set of this schema with `provided` (the JS entries of the current server code) in the place of its
    /// provided part: its declared part stays. Each entry is checked against this schema. `stamp` is the number of the
    /// live generation whose server code gave `provided` ([`AuditSet::stamp`]).
    ///
    /// # Errors
    ///
    /// `audit_registration` for the first entry that [`AuditSet::add`] refuses.
    pub fn audit_with(&self, provided: &[AuditRegistration], stamp: u64) -> Result<AuditSet, AuditRegistrationError> {
        let mut set = AuditSet { stamp, ..self.audit().declared() };
        for registration in provided {
            set.add(self, registration, true)?;
        }
        Ok(set)
    }
}

/// The checks of one registration against `schema` (see [`AuditSet::add`]), and its collection and entry. A relation
/// target that `schema` does not have is a built-in collection only when the schema is the schema of one package alone
/// (`compile_rust`); its read rule is then checked at the start, with the merged schema.
fn check_registration(schema: &Schema, registration: &AuditRegistration) -> Result<(CollectionName, AuditEntry), AuditRegistrationError> {
    let AuditRegistration { package, collection: short, fields, parent } = registration;
    let refuse = |reason: String| AuditRegistrationError { reason };
    // A built-in package registers nothing: `CollectionName::new` would give a built-in collection.
    let owned = CollectionName::new(package, short).ok().filter(|_| !package.is_builtin());
    let Some((collection, audited)) = owned.and_then(|name| schema.collections.get(&name).map(|found| (name, found))) else {
        return Err(refuse(format!("the collection {short:?} is not a collection of the package {package}")));
    };
    if fields.is_empty() || fields.len() > MAX_AUDIT_FIELDS {
        return Err(refuse(format!("the registration of {collection} names {} fields; it names 1 to {MAX_AUDIT_FIELDS}", fields.len())));
    }
    let mut seen = BTreeSet::new();
    for field in fields {
        if SYSTEM_COLUMNS.contains(&field.as_str()) {
            return Err(refuse(format!("the field {field:?} of {collection} is a system column")));
        }
        let Some(found) = audited.fields.get(field) else {
            return Err(refuse(format!("the collection {collection} has no field {field:?}")));
        };
        if found.read.is_some() {
            return Err(refuse(format!(
                "the field {field:?} of {collection} has a read rule: an audit row has one read rule for all its values"
            )));
        }
        if !seen.insert(field) {
            return Err(refuse(format!("the field {field:?} of {collection} is given two times")));
        }
    }
    if let Some(parent) = parent {
        let Some(Field { field_type: FieldType::Relation { target, .. }, required: true, .. }) = audited.fields.get(parent) else {
            return Err(refuse(format!("the parent {parent:?} of {collection} is not a required relation field")));
        };
        if target.package().is_some_and(|owner| owner != package) {
            return Err(refuse(format!(
                "the parent {parent:?} of {collection} points to {target} of another package; a parent points to its own package or the core"
            )));
        }
        // Controller ruling R-P1: the one proof that is cheap. Any other parent wider than its record is a choice of the
        // package author, and the docs warn of it.
        let wider = schema.collections.get(target).is_some_and(|found| each_user_reads(found.rules.read.as_ref()))
            && !each_user_reads(audited.rules.read.as_ref());
        if wider {
            return Err(refuse(format!(
                "the parent {parent:?} of {collection} is wider than the record: each signed-in user reads {target}"
            )));
        }
    }
    Ok((collection, AuditEntry { fields: fields.clone(), parent: parent.clone() }))
}

/// True when a read rule lets each signed-in user read each row: `{}`, or an `_and` of such rules.
fn each_user_reads(rule: Option<&RowRule>) -> bool {
    fn always(expr: &Expr) -> bool {
        matches!(expr, Expr::And(items) if items.iter().all(always))
    }
    matches!(rule, Some(RowRule::Pure(expr)) if always(expr))
}

/// What a commit needs to write its audit rows beside the capture: the schema (the field types of a captured row), the
/// actor of the commit, and the source of the row ids (as for a job id: a seed run makes the same ids at each run).
#[derive(Clone, Copy)]
pub(crate) struct AuditCommit<'a> {
    /// Read for the field types only. The registered collections come from `Feed::audit`, which is the `Schema::audit` of
    /// this same schema: one source.
    pub(crate) schema: &'a Schema,
    pub(crate) actor: &'a AuditActor,
    pub(crate) seed: Option<&'a SeedSource>,
    pub(crate) next_id: &'a AtomicU64,
}

/// One audit row before its insert.
struct AuditRow {
    op: Operation,
    collection: String,
    record: String,
    parent: Option<String>,
    changes: serde_json::Value,
}

/// Writes the audit rows of the commit at the time `at` in the open transaction on `conn`: one row for each record
/// of a registered collection that the transaction left changed in a registered field. The inserts run under the raw
/// mark of the capture, so no hook sees them as record changes; the stamping pass after this gives them their `_seq`,
/// and they reach the subscribers with the commit.
///
/// # Errors
///
/// `storage` when an insert fails or a value does not convert to JSON text; `storage` with `audit_unrecordable` when a
/// changed row of a registered collection cannot be read (`capture::audit_changes`).
pub(crate) fn write_rows(conn: &Connection, feed: &Feed<'_>, commit: AuditCommit<'_>, at: i64) -> Result<(), WriteError> {
    if feed.audit.is_empty() {
        return Ok(());
    }
    let mut rows = Vec::new();
    for (collection, entry) in feed.audit.iter() {
        for change in crate::capture::audit_changes(feed, commit.schema, collection)? {
            if let Some(row) = row_of(collection, entry, change)? {
                rows.push(row);
            }
        }
    }
    if rows.is_empty() {
        return Ok(());
    }
    let _raw = feed.capture.raw_mark();
    let (kind, actor) = (commit.actor.kind.as_str(), commit.actor.user.as_deref());
    for row in rows {
        let id = crate::jobs::new_job_id(at, commit.seed, commit.next_id);
        let changes = serde_json::to_string(&row.changes).map_err(|e| write_storage(format!("the changes of an audit row: {e}")))?;
        conn.execute(INSERT, rusqlite::params![id, at, row.op.as_str(), row.collection, row.record, row.parent, kind, actor, changes])
            .map_err(|e| write_storage(format!("the audit row of {} {}: {e}", row.collection, row.record)))?;
    }
    Ok(())
}

/// The audit row of one change of a record of `collection`; `None` when no registered field changed.
fn row_of(collection: &CollectionName, entry: &AuditEntry, change: RecordChange) -> Result<Option<AuditRow>, WriteError> {
    let RecordChange { operation, id, record, old } = change;
    let mut changes = serde_json::Map::new();
    for field in &entry.fields {
        let before = value_of(old.as_ref(), field);
        let after = value_of(record.as_ref(), field);
        // A delete keeps the last value of each field; a create and an update keep the fields that changed.
        if operation == Operation::Delete || before != after {
            changes.insert(field.clone(), serde_json::Value::Array(vec![recorded(&before)?, recorded(&after)?]));
        }
    }
    if changes.is_empty() {
        return Ok(None);
    }
    // The parent of a deleted record is its last value.
    let parent = entry.parent.as_ref().and_then(|field| match value_of(record.as_ref().or(old.as_ref()), field) {
        Value::Text(text) => Some(text),
        _ => None,
    });
    let record = id.as_str().to_string();
    Ok(Some(AuditRow { op: operation, collection: collection.to_string(), record, parent, changes: changes.into() }))
}

/// The value of `field` in `row`: null when there is no row or no such field.
fn value_of(row: Option<&Row>, field: &str) -> Value {
    row.and_then(|row| row.get(field)).cloned().unwrap_or(Value::Null)
}

/// The JSON of a recorded value: the value, or `{"_truncated": <bytes>}` when its JSON text is longer than
/// [`MAX_VALUE_BYTES`].
///
/// # Errors
///
/// `storage` when the value does not convert to JSON.
fn recorded(value: &Value) -> Result<serde_json::Value, WriteError> {
    let json = serde_json::to_value(value).map_err(|e| write_storage(format!("a value of an audit row does not convert to JSON: {e}")))?;
    let bytes = json.to_string().len();
    Ok(if bytes > MAX_VALUE_BYTES { serde_json::json!({ "_truncated": bytes }) } else { json })
}
