//! Who a read or a write acts for, and the rule steps of a write: `authorize_insert`, `authorize_update` and
//! `authorize_delete`. `apply` (a client's write and a write of server code) and `check_on` (`can` and
//! `authorize` of server code) call these three functions, so there is one code path for the row rules and
//! the field write rules of a write (spec section 10.2).
use std::collections::BTreeSet;

use rusqlite::Connection;

use crate::{
    database::{
        Database, WriteError, allow, check_field_writes, id_text, insert_changes, normalize, prepare_insert, rule_passes, update_changes,
    },
    names::{CollectionName, RowId},
    scalar::{Row, User},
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
/// nothing from them. Full authority skips each step.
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
    allow(conn, schema, collection, "update", spec.rules.update.as_ref(), old, user, Some(id))?;
    allow(conn, schema, collection, "update", spec.rules.update.as_ref(), new, user, Some(id))?;
    check_field_writes(collection, spec, update_changes(conn, schema, collection, spec, set, old, user)?, old, user)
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

/// The stored row with `set` on it: the row of an update before its hook. `_version` is left out: a write
/// does not set it.
pub(crate) fn merged_row(old: &Row, set: &Row) -> Row {
    let mut new = old.clone();
    new.remove("_version");
    new.extend(set.iter().map(|(name, value)| (name.clone(), value.clone())));
    new
}

/// The answer of `can`: runs `authorize_*` (or the read rule) on `conn` and maps `rule_denied` to `false`.
///
/// `record` is the row as the caller has it: the new row for `Create`, the stored row for the others. The
/// row is prepared as `apply` prepares it, so that the answer is the answer of the write: for `Create`,
/// the defaults and the normalization (`prepare_insert`); for `Update` with `set`, the normalized `set`
/// on the record (`merged_row`). `Update` without `set` runs the update rule on the record only. `Read`
/// runs the read rule; a collection with no read rule is `false`. It runs no other rule code.
///
/// # Errors
///
/// An unknown collection, `set` with an `id` (`invalid_row`, as the write), or a SQLite failure of a
/// rule with `exists`.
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
    let checked = match (operation, set) {
        (CheckOperation::Read, _) => {
            return match spec.rules.read.as_ref() {
                Some(rule) => rule_passes(conn, schema, collection, rule, user, record, None),
                None => Ok(false),
            };
        }
        (CheckOperation::Create, _) => {
            let (sent, row) = prepare_insert(spec, record.clone());
            authorize_insert(conn, schema, collection, spec, &authority, &sent, &row)
        }
        (CheckOperation::Update, Some(set)) => {
            if set.contains_key("id") {
                return Err(WriteError::InvalidRow { collection: collection.clone(), message: "field \"id\" cannot be changed".into() });
            }
            let mut set = set.clone();
            normalize(spec, &mut set);
            let new = merged_row(record, &set);
            authorize_update(conn, schema, collection, spec, &authority, &id_text(record), record, &set, &new)
        }
        (CheckOperation::Update, None) => {
            allow(conn, schema, collection, "update", spec.rules.update.as_ref(), record, user, Some(&id_text(record)))
        }
        (CheckOperation::Delete, _) => authorize_delete(conn, schema, collection, spec, &authority, record),
    };
    match checked {
        Ok(()) => Ok(true),
        Err(error) if error.code() == "rule_denied" => Ok(false),
        Err(error) => Err(error),
    }
}

impl Database {
    /// `can` of server code outside a transaction: [`CheckOperation`] for `user` on `record` (and `set` for
    /// an update), on a reader connection. See `check_on`: it runs the same rule steps as a write.
    ///
    /// # Errors
    ///
    /// An unknown collection, `set` with an `id`, or a SQLite failure.
    pub fn check(
        &self,
        user: &User,
        operation: CheckOperation,
        collection: &CollectionName,
        record: &Row,
        set: Option<&Row>,
    ) -> Result<bool, WriteError> {
        let schema = self.schema();
        let answer = self.with_reader(|conn| Ok(check_on(conn, schema, user, operation, collection, record, set)));
        answer.map_err(|error| WriteError::Storage(error.to_string()))?
    }
}
