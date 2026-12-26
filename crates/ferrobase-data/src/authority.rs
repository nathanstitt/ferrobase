//! Who a read or a write acts for, and the rule steps of a write: `authorize_insert`, `authorize_update` and
//! `authorize_delete`. `apply` (a client's write and a write of server code) and `check_on` (`can` and
//! `authorize` of server code) call these three functions, so there is one code path for the row rules and
//! the field write rules of a write (spec section 10.2).
use std::collections::BTreeSet;

use rusqlite::Connection;

use crate::{
    database::{
        Database, QueryError, WriteError, allow, check_field_writes, check_new_id, insert_changes, prepare_insert, prepare_update,
        read_row, rule_passes, update_changes,
    },
    names::{CollectionName, RowId},
    scalar::{Row, User, Value},
    schema::{Collection, Schema},
};

/// Who a read or a write acts for.
#[derive(Debug, Clone, PartialEq)]
pub enum Authority {
    /// Server code: no rule applies, no field is hidden.
    Full,
    /// The rules of this user apply.
    User(User),
}

impl Authority {
    /// The user whose rules apply; `None` for full authority.
    #[must_use]
    pub fn user(&self) -> Option<&User> {
        match self {
            Authority::Full => None,
            Authority::User(user) => Some(user),
        }
    }
}

/// The operation of a check (`can`, `authorize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOperation {
    /// The read rule.
    Read,
    /// The create rule and the field write rules of an insert.
    Create,
    /// The update rule, and with the changed fields also the rule on the merged row and the field write rules.
    Update,
    /// The delete rule.
    Delete,
}

/// The rule steps of an insert, in the order that `apply` had them: the create rule on the new row (after
/// defaults and normalization, before the hook), then the field write rules of the fields that the writer
/// sent (`sent`, the keys before defaults) with another value than the server fills. Full authority skips both.
pub(crate) fn authorize_insert(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    spec: &Collection,
    authority: &Authority,
    sent: &BTreeSet<String>,
    row: &Row,
) -> Result<(), WriteError> {
    let Authority::User(user) = authority else { return Ok(()) };
    refuse_derived(collection, spec, sent.iter())?;
    // An `exists` of the create rule reads the batch's earlier ops; one on this table does not see this row.
    allow(conn, schema, collection, "create", spec.rules.create.as_ref(), row, user, None)?;
    // The hook's changes after this step are not checked.
    check_field_writes(collection, spec, insert_changes(spec, sent, row), row, user)
}

/// The rule steps of an update of the row `id`: the update rule on the stored row `old` (the user must be
/// allowed to change the row as it is), then on the merged row `new` (else a user could give a row away),
/// then the field write rules of `set` (normalized), judged on the stored row. In both row checks an `exists`
/// on this table leaves this row out, so that "no other row has my room and hour" asks about the other rows.
/// The field write rules come after both row checks, so that a user who cannot update the row learns
/// nothing from them. Full authority skips each step. For a user, `old` is a row that the user can read: the
/// callers make it with `visible_to`, and a row that the user cannot read is `not_found` before this step.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the check; a struct would only rename them")]
pub(crate) fn authorize_update(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    spec: &Collection,
    authority: &Authority,
    id: &RowId,
    old: &Row,
    set: &Row,
    new: &Row,
) -> Result<(), WriteError> {
    let Authority::User(user) = authority else { return Ok(()) };
    refuse_derived(collection, spec, set.keys())?;
    allow(conn, schema, collection, "update", spec.rules.update.as_ref(), old, user, Some(id))?;
    allow(conn, schema, collection, "update", spec.rules.update.as_ref(), new, user, Some(id))?;
    check_field_writes(collection, spec, update_changes(spec, set, old, user), old, user)
}

/// Refuses a write of a user that names a `derived` field (spec 10.1): only the server writes one. The check reads
/// only the schema, so it runs before the rules and tells nothing about the row. `invalid_row` names the field.
fn refuse_derived<'a>(collection: &CollectionName, spec: &Collection, names: impl Iterator<Item = &'a String>) -> Result<(), WriteError> {
    match names.into_iter().find(|name| spec.fields.get(name.as_str()).is_some_and(|field| field.derived)) {
        Some(name) => Err(WriteError::InvalidRow {
            collection: collection.clone(),
            message: format!("the field \"{name}\" is derived: only the server writes it"),
            field: Some(name.clone()),
        }),
        None => Ok(()),
    }
}

/// The rule step of a delete: the delete rule of the named row only, on the stored row `old`, before the
/// delete and its cascades. Full authority skips it.
pub(crate) fn authorize_delete(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    spec: &Collection,
    authority: &Authority,
    old: &Row,
) -> Result<(), WriteError> {
    let Authority::User(user) = authority else { return Ok(()) };
    allow(conn, schema, collection, "delete", spec.rules.delete.as_ref(), old, user, None)
}

/// Whether `user` may read the stored row `row`: the read rule passes for it (an `exists` of the rule counts
/// every row, as a read does). A collection with no read rule lets no user read a row.
pub(crate) fn readable(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    spec: &Collection,
    user: &User,
    row: &Row,
) -> Result<bool, WriteError> {
    match spec.rules.read.as_ref() {
        Some(rule) => rule_passes(conn, schema, collection, rule, user, row, None),
        None => Ok(false),
    }
}

/// The stored row of an update or a delete as the write of `authority` may know it. For a user, a row that the
/// read rule refuses is `None`, the same as a row that does not exist: the write then gives `not_found`, its guards
/// get no `old`, and the user cannot learn from the answer that a row they cannot read exists (no existence
/// oracle, spec section 9.1). A row that the user can read keeps the update and delete rules' own answer
/// (`rule_denied`), because the user knows that it exists. Full authority sees every row.
pub(crate) fn visible_to(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    spec: &Collection,
    authority: &Authority,
    stored: Option<Row>,
) -> Result<Option<Row>, WriteError> {
    let (Authority::User(user), Some(row)) = (authority, &stored) else { return Ok(stored) };
    Ok(if readable(conn, schema, collection, spec, user, row)? { stored } else { None })
}

/// The stored row with `set` on it: the row of an update before its hook. `_version` is left out: a write
/// does not set it.
pub(crate) fn merged_row(old: &Row, set: &Row) -> Row {
    let mut new = old.clone();
    new.remove("_version");
    new.extend(set.iter().map(|(name, value)| (name.clone(), value.clone())));
    new
}

/// The id of the record of a check: a text that is a ULID, else `invalid_row` (the error of a write whose
/// row has such an id).
fn record_id(collection: &CollectionName, record: &Row) -> Result<RowId, WriteError> {
    match record.get("id") {
        Some(Value::Text(id)) => {
            check_new_id(collection, record)?;
            Ok(RowId::from(id.as_str()))
        }
        _ => Err(WriteError::InvalidRow {
            collection: collection.clone(),
            message: "the record has no id; a check needs the id of the row".into(),
            field: Some("id".into()),
        }),
    }
}

/// The answer of `can`: runs the rule steps of the write (or the read rule) on `conn` and maps `rule_denied`
/// to `false`.
///
/// What `record` is used for: for `Create` it is the candidate row, prepared as the write prepares it
/// (`prepare_insert`). For `Read`, `Update` and `Delete` only its id is used: the stored row with that id is
/// read on `conn` with full authority (`read_row`), and the rule runs on it, never on the caller's copy (which
/// can lack hidden fields, or hold values that are not stored). For `Update`, `set` (none is an empty `set`)
/// gives the merged row as the write makes it (`prepare_update`), and `authorize_update` judges the stored and
/// the merged row. A row that does not exist, and a row that the user cannot read (`visible_to`), is `false`, the
/// same answer as a refused row: the write gives `not_found` for both. `Read` runs the read rule; a collection with
/// no read rule is `false`. It runs no other rule code.
///
/// # Errors
///
/// An unknown collection; for `Read`, `Update` and `Delete` a record with no id or with an id that is not a
/// ULID (`invalid_row`); `set` with an `id` (`invalid_row`, as the write); for `Create` a `record`, and for
/// `Update` a `set`, that names a `derived` field (`invalid_row` with the field, as the write: only the server writes
/// one); or a SQLite failure.
pub(crate) fn check_on(
    conn: &Connection,
    schema: &Schema,
    user: &User,
    operation: CheckOperation,
    collection: &CollectionName,
    record: &Row,
    set: Option<&Row>,
) -> Result<bool, WriteError> {
    let spec = schema.collections.get(collection).ok_or_else(|| WriteError::UnknownCollection(collection.clone()))?;
    let authority = Authority::User(user.clone());
    // The stored row as the write of the user knows it: a row that the user cannot read is no row (`visible_to`).
    let stored = || -> Result<Option<(RowId, Row)>, WriteError> {
        let id = record_id(collection, record)?;
        let row = visible_to(conn, schema, collection, spec, &authority, read_row(conn, collection, spec, &id)?)?;
        Ok(row.map(|row| (id, row)))
    };
    let checked = match operation {
        CheckOperation::Create => {
            // A document id that the write would make is a new random ULID here too; the check makes no seed id.
            let fallback = std::sync::atomic::AtomicU64::new(0);
            let (sent, row) = prepare_insert(spec, record.clone(), &mut || crate::jobs::new_job_id(0, None, &fallback));
            authorize_insert(conn, schema, collection, spec, &authority, &sent, &row)
        }
        CheckOperation::Read => return Ok(stored()?.is_some()),
        CheckOperation::Update => {
            let Some((id, stored)) = stored()? else { return Ok(false) };
            let (set, new) = prepare_update(collection, spec, &stored, set.cloned().unwrap_or_default())?;
            authorize_update(conn, schema, collection, spec, &authority, &id, &stored, &set, &new)
        }
        CheckOperation::Delete => {
            let Some((_, stored)) = stored()? else { return Ok(false) };
            authorize_delete(conn, schema, collection, spec, &authority, &stored)
        }
    };
    denied_is_false(checked)
}

/// `true` for a rule step that passed, `false` for one that a rule refused, and every other error as it is.
fn denied_is_false(checked: Result<(), WriteError>) -> Result<bool, WriteError> {
    match checked {
        Ok(()) => Ok(true),
        Err(error) if error.code() == "rule_denied" => Ok(false),
        Err(error) => Err(error),
    }
}

impl Database {
    /// `can` of server code outside a transaction, on a reader connection: whether the write (or the read)
    /// of `operation` by `user` passes the rules. For `Create`, `record` is the candidate row. For `Read`,
    /// `Update` and `Delete` only the id of `record` is used: the rules run on the stored row (and for
    /// `Update` on the merged row of `set`), as the write runs them; a row that does not exist, or that the user
    /// cannot read, is `false`.
    /// See `check_on`.
    ///
    /// # Errors
    ///
    /// An unknown collection, a record with no id or a bad id (not for `Create`), `set` with an `id`, or a
    /// SQLite failure. A read that a stop round of the WAL ceiling stopped is `WriteError::Busy` (`server_busy`,
    /// spec 8.10): the caller can send it again.
    pub fn check(
        &self,
        user: &User,
        operation: CheckOperation,
        collection: &CollectionName,
        record: &Row,
        set: Option<&Row>,
    ) -> Result<bool, WriteError> {
        let schema = self.schema();
        let answer = self.with_watched_reader(|conn, stopped| {
            match check_on(conn, &schema, user, operation, collection, record, set) {
                // A statement that the round interrupted: the rules turn the SQLite error into `storage`.
                Err(WriteError::Storage(_)) if stopped.load(std::sync::atomic::Ordering::SeqCst) => Err(QueryError::Stopped),
                checked => Ok(checked),
            }
        });
        match answer {
            Ok(checked) => checked,
            Err(QueryError::Stopped) => Err(WriteError::Busy),
            Err(error) => Err(WriteError::Storage(error.to_string())),
        }
    }
}
