//! The reads of server code: `db.get` and `db.find` of `ferrobase:server` (spec section 6.3), with full
//! authority or with the rules of a user. Each read gets its condition from `Database::condition`, the one
//! code path of the read rule (spec section 10.2): the rule is in the SQL `WHERE` of the one statement, so
//! a row that the rule refuses is never read, never counted toward a limit, and never matched by a filter.
use rusqlite::Connection;

use crate::{
    authority::{Authority, visible_to},
    database::{Database, QueryError, WriteError, condition_in, projected, rows_by_ids, select_rows},
    expr::Expr,
    names::{CollectionName, RowId},
    order::{CheckedOrder, Extent, OrderError, OrderTerm},
    scalar::{Row, User},
    schema::{Collection, Schema},
};

/// The definition of `collection`, or `UnknownCollection`.
fn definition<'a>(schema: &'a Schema, collection: &CollectionName) -> Result<&'a Collection, QueryError> {
    schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.clone()))
}

/// The most rows that one `find_records` returns. With no `limit`, a read of more rows is
/// `QueryError::TooManyRows`; a `limit` is 1 to this number.
pub const MAX_FIND_ROWS: usize = 10_000;

/// The row `id` of `collection` as `authority` sees it, on `conn` (a reader's transaction, or the open
/// transaction of the writer). `None` when there is no such row, or when the read rule refuses it for the
/// user. A row is projected for the user (`project_row`).
pub(crate) fn get_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    id: &RowId,
) -> Result<Option<Row>, QueryError> {
    let definition = definition(schema, collection)?;
    let condition = condition_in(schema, definition, authority, collection, None, CheckedOrder::ID)?;
    let rows = rows_by_ids(conn, collection, &condition, authority, &[id], |_| Ok(()))?;
    Ok(rows.into_iter().next())
}

/// The rows of `collection` that `authority` may read and that match `filter`, in the order of `order`, then
/// `id` (the order of `id` when `order` is empty), at most `limit` of them (decision D5: a plain `LIMIT`, no
/// ties past it). The checks are those of a `sub`: `check_filter` (with full authority no field is refused as
/// hidden; a user value is refused for each authority, with `ExprError::UserNotAllowed`) and `check_order`
/// with 1 to 3 terms. The null rules and the kinds are those of a rule: the filter compiles with the engine
/// of a `sub`.
///
/// # Errors
///
/// An unknown collection; a filter that `check_filter` refuses (`invalid_expression`); an order that
/// `check_order` refuses, or a `limit` of 0 or above [`MAX_FIND_ROWS`] (`invalid_order`); with no `limit`,
/// more than [`MAX_FIND_ROWS`] rows (`too_many_rows`); or a SQLite failure.
pub(crate) fn find_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    filter: Option<&Expr>,
    order: &[OrderTerm],
    limit: Option<usize>,
) -> Result<Vec<Row>, QueryError> {
    let definition = definition(schema, collection)?;
    if let Some(filter) = filter {
        definition.check_filter_for(filter, authority).map_err(QueryError::InvalidExpression)?;
    }
    let order = if order.is_empty() {
        CheckedOrder::ID
    } else {
        definition.checked_order(order, &Extent::All, authority).map_err(QueryError::InvalidOrder)?
    };
    if limit.is_some_and(|limit| limit == 0 || limit > MAX_FIND_ROWS) {
        return Err(QueryError::InvalidOrder(OrderError::LimitOutOfRange { max: MAX_FIND_ROWS }));
    }
    let condition = condition_in(schema, definition, authority, collection, filter, order)?;
    // With no limit, one row more than the most tells a full result from one that is too large.
    let rows = select_rows(conn, collection, &condition, Some(limit.unwrap_or(MAX_FIND_ROWS + 1)))?;
    if limit.is_none() && rows.len() > MAX_FIND_ROWS {
        tracing::debug!(collection = %collection, limit = MAX_FIND_ROWS, "a read of server code has too many rows");
        return Err(QueryError::TooManyRows { limit: MAX_FIND_ROWS });
    }
    Ok(projected(definition, authority, rows))
}

impl Database {
    /// `db.get` of server code outside a transaction: `get_on` on a reader connection.
    ///
    /// # Errors
    ///
    /// An unknown collection, or a SQLite failure.
    pub fn get_record(&self, authority: &Authority, collection: &CollectionName, id: &RowId) -> Result<Option<Row>, QueryError> {
        self.with_reader(|conn| get_on(conn, self.schema(), authority, collection, id))
    }

    /// `db.find` of server code outside a transaction: `find_on` on a reader connection.
    ///
    /// # Errors
    ///
    /// As `find_on`.
    pub fn find_records(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        limit: Option<usize>,
    ) -> Result<Vec<Row>, QueryError> {
        self.with_reader(|conn| find_on(conn, self.schema(), authority, collection, filter, order, limit))
    }

    /// The stored rows of `ids` for `old` of the guards of a write by `user`, from one read transaction. `None` for
    /// an id with no row, and for a row that the read rule refuses to `user`: a guard of a row that the user cannot
    /// read gets what it gets for a row that does not exist, as the write in a transaction does (no existence
    /// oracle, spec section 9.1).
    ///
    /// Each row holds every field, with no field read rule applied (a guard is server code). Never give these rows
    /// to code that acts as a user, and never send them to a client: a row for a user comes from `get_record` or
    /// `find_records` with [`Authority::User`].
    ///
    /// # Errors
    ///
    /// An unknown collection, or a SQLite failure.
    pub fn stored_rows(&self, user: &User, ids: &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError> {
        let schema = self.schema();
        let as_user = Authority::User(user.clone());
        self.with_reader(|conn| {
            ids.iter()
                .map(|(collection, id)| {
                    let stored = get_on(conn, schema, &Authority::Full, collection, id)?;
                    let spec = definition(schema, collection)?;
                    // The read rule fails only on SQLite (`rule_passes`).
                    visible_to(conn, schema, collection, spec, &as_user, stored).map_err(|error| match error {
                        WriteError::Storage(cause) => QueryError::Storage(cause),
                        other => QueryError::Storage(other.to_string()),
                    })
                })
                .collect()
        })
    }
}
