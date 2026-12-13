//! The reads of server code: `db.get` and `db.find` of `ferrobase:server` (spec section 6.3), with full
//! authority or with the rules of a user. Each read gets its condition from `Database::condition`, the one
//! code path of the read rule (spec section 10.2): the rule is in the SQL `WHERE` of the one statement, so
//! a row that the rule refuses is never read, never counted toward a limit, and never matched by a filter.
use rusqlite::Connection;

use crate::{
    aggregate::{AggregateQuery, AggregateSnapshot},
    authority::Authority,
    database::{Database, QueryError, aggregate_on, condition_in, expand_on, projected, rows_by_ids, select_rows},
    expand::{ExpandError, ExpandLimits, ExpandPlan, Link, NodeRows},
    expr::Expr,
    names::{CollectionName, RowId},
    order::{CheckedOrder, Extent, OrderError, OrderTerm},
    scalar::{Row, User, Value},
    schema::{Collection, Schema},
};

/// The key of a record of `db.find` that holds its related records.
const EXPAND_KEY: &str = "expand";

/// Refuses a plan whose root or node collections have a field that the key `expand` would hide.
fn check_reserved(schema: &Schema, root: &CollectionName, plan: &ExpandPlan) -> Result<(), QueryError> {
    let collections = std::iter::once(root).chain(plan.nodes().iter().map(|node| &node.collection));
    for collection in collections {
        if definition(schema, collection)?.fields.contains_key(EXPAND_KEY) {
            return Err(QueryError::InvalidExpand(ExpandError::ReservedField { collection: collection.clone() }));
        }
    }
    Ok(())
}

/// What a node of the plan gives for the rows that it was read for, by index in the plan.
struct Related<'a> {
    plan: &'a ExpandPlan,
    nodes: Vec<Option<&'a NodeRows>>,
}

impl Related<'_> {
    fn new<'a>(plan: &'a ExpandPlan, nodes: &'a [NodeRows]) -> Related<'a> {
        let mut by_index: Vec<Option<&NodeRows>> = vec![None; plan.nodes().len()];
        for node in nodes {
            if let Some(slot) = by_index.get_mut(node.node) {
                *slot = Some(node);
            }
        }
        Related { plan, nodes: by_index }
    }

    /// The `expand` object of `parent_row`, a row of the node `parent` (`None`: the root): one key for each child node
    /// that was read, named by the last segment of its path. A forward node gives the related row, and no key for a link
    /// that is null or whose target the user may not read (the two look the same); a back node gives the list of the
    /// readable children, empty for none. A node that was left out, and a back node of a parent that has more readable
    /// children than the cap, give no key: an absent key is never a complete empty list.
    fn of(&self, parent: Option<usize>, parent_row: &Row) -> Result<serde_json::Map<String, serde_json::Value>, QueryError> {
        let mut object = serde_json::Map::new();
        for (index, node) in self.plan.children(parent) {
            let Some(read) = self.nodes.get(index).copied().flatten() else {
                continue;
            };
            let key = node.path.rsplit('.').next().unwrap_or(&node.path).to_string();
            match &node.link {
                Link::Forward { field } => {
                    let Some(Value::Text(target)) = parent_row.get(field) else {
                        continue;
                    };
                    if let Some(related) = read.rows.iter().find(|row| matches!(row.get("id"), Some(Value::Text(id)) if id == target)) {
                        object.insert(key, self.record(index, related)?);
                    }
                }
                Link::Back { field } => {
                    let Some(Value::Text(parent_id)) = parent_row.get("id") else {
                        continue;
                    };
                    if read.capped.iter().any(|capped| capped.as_str() == parent_id) {
                        continue;
                    }
                    let children = read.rows.iter().filter(|row| matches!(row.get(field), Some(Value::Text(id)) if id == parent_id));
                    let list = children.map(|child| self.record(index, child)).collect::<Result<Vec<_>, _>>()?;
                    object.insert(key, serde_json::Value::Array(list));
                }
            }
        }
        Ok(object)
    }

    /// A related row as JSON, with its own `expand` when the plan goes deeper from its node.
    fn record(&self, index: usize, row: &Row) -> Result<serde_json::Value, QueryError> {
        let mut record = serde_json::to_value(row).map_err(|cause| QueryError::Internal(format!("a related row as JSON: {cause}")))?;
        if self.plan.children(Some(index)).next().is_some()
            && let Some(fields) = record.as_object_mut()
        {
            fields.insert(EXPAND_KEY.to_string(), serde_json::Value::Object(self.of(Some(index), row)?));
        }
        Ok(record)
    }
}

/// The related records of `plan` for `rows`, which `find_on` read for `authority` on `conn`: each row gets the key `expand` (see
/// `Related::of`). The related rows pass the read rule of their own collections and the field rules of the user, so a row
/// that the user may not read is nowhere in the answer.
pub(crate) fn expanded_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    mut rows: Vec<Row>,
    plan: &ExpandPlan,
) -> Result<Vec<Row>, QueryError> {
    check_reserved(schema, collection, plan)?;
    let nodes = expand_on(conn, schema, authority, collection, &rows, plan, ExpandLimits::default())?;
    let related = Related::new(plan, &nodes);
    for row in &mut rows {
        let object = related.of(None, row)?;
        row.insert(EXPAND_KEY.to_string(), Value::Json(serde_json::Value::Object(object)));
    }
    Ok(rows)
}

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

    /// `find_records` with the related records of `plan`: each record has the key `expand`, with the related records by
    /// the last segment of their path (a forward relation gives the record, and no key when its link is null or its target is
    /// hidden; a back relation gives the list). The rows and the related rows come from one read transaction.
    ///
    /// # Errors
    ///
    /// As `find_on`; also a collection of the read that has a field named `expand` (`invalid_expand`), and a plan that does not
    /// fit the schema.
    pub fn find_records_expanded(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        limit: Option<usize>,
        plan: &ExpandPlan,
    ) -> Result<Vec<Row>, QueryError> {
        self.with_reader(|conn| {
            let rows = find_on(conn, self.schema(), authority, collection, filter, order, limit)?;
            expanded_on(conn, self.schema(), authority, collection, rows, plan)
        })
    }

    /// The groups of an aggregate of `collection` for `authority`: with a user, the read rule and the field read rules apply
    /// as for an `agg` frame; with full authority, none.
    ///
    /// # Errors
    ///
    /// As `query_aggregate`.
    pub fn aggregate_records(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        query: &AggregateQuery,
    ) -> Result<AggregateSnapshot, QueryError> {
        self.with_reader(|conn| aggregate_on(conn, self.schema(), authority, collection, filter, query))
    }

    /// The related rows of `rows` along `plan`, for `authority`, with `ExpandLimits::default()` and no `only` filter.
    ///
    /// # Errors
    ///
    /// A plan that does not fit the schema and `collection` (`invalid_expand`), or a SQLite failure.
    pub fn expand_records(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        rows: &[Row],
        plan: &ExpandPlan,
    ) -> Result<Vec<NodeRows>, QueryError> {
        self.with_reader(|conn| expand_on(conn, self.schema(), authority, collection, rows, plan, ExpandLimits::default()))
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
        // The user's read decides (the read rule in the SQL of a read, as `db.as(user).get` has it); the full read gives
        // the row with every field. Both are reads, so each error is the read's own `QueryError`.
        self.with_reader(|conn| {
            ids.iter()
                .map(|(collection, id)| match get_on(conn, schema, &as_user, collection, id)? {
                    Some(_) => get_on(conn, schema, &Authority::Full, collection, id),
                    None => Ok(None),
                })
                .collect()
        })
    }
}
