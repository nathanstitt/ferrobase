//! The reads of server code: `db.get` and `db.find` of `ferrobase:server` (spec section 6.3), with full
//! authority or with the rules of a user. Each read gets its condition from `Database::condition`, the one
//! code path of the read rule (spec section 10.2): the rule is in the SQL `WHERE` of the one statement, so
//! a row that the rule refuses is never read, never counted toward a limit, and never matched by a filter.
use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use crate::{
    aggregate::{AggregateError, AggregateFn, AggregateQuery, AggregateSnapshot, Measure},
    authority::Authority,
    database::{
        Condition, Database, QueryError, aggregate_groups_on, aggregate_on, condition_in, expand_on, projected, rows_by_ids, select_rows,
    },
    expand::{ExpandError, ExpandLimits, ExpandPlan, Link, NodeRows},
    expr::Expr,
    names::{CollectionName, RowId},
    order::{CheckedOrder, Extent, OrderError, OrderTerm},
    scalar::{Row, Scalar, User, Value},
    schema::{Collection, Schema},
};

/// The key of a record of `db.find` that holds its related records.
const EXPAND_KEY: &str = "expand";

/// The name of the one measure of `Database::count_groups`.
const COUNT_MEASURE: &str = "rows";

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
    nodes: Vec<Option<Indexed<'a>>>,
}

/// The rows of one node, indexed once, so that the object of each parent row costs no search of the node's rows.
enum Indexed<'a> {
    /// The rows by id.
    Forward(HashMap<&'a str, &'a Row>),
    /// The rows by the value of the link field, each list in the id order of the node's rows; and the capped parents.
    Back { children: HashMap<&'a str, Vec<&'a Row>>, capped: HashSet<&'a str> },
}

fn text_of<'a>(row: &'a Row, field: &str) -> Option<&'a str> {
    match row.get(field) {
        Some(Value::Text(text)) => Some(text.as_str()),
        _ => None,
    }
}

impl<'a> Indexed<'a> {
    fn new(link: &Link, read: &'a NodeRows) -> Indexed<'a> {
        match link {
            Link::Forward { .. } => Indexed::Forward(read.rows.iter().filter_map(|row| Some((text_of(row, "id")?, row))).collect()),
            Link::Back { field } => {
                let mut children: HashMap<&str, Vec<&Row>> = HashMap::new();
                for row in &read.rows {
                    if let Some(parent) = text_of(row, field) {
                        children.entry(parent).or_default().push(row);
                    }
                }
                Indexed::Back { children, capped: read.capped.iter().map(RowId::as_str).collect() }
            }
        }
    }
}

impl Related<'_> {
    fn new<'a>(plan: &'a ExpandPlan, nodes: &'a [NodeRows]) -> Related<'a> {
        let mut by_index: Vec<Option<Indexed<'a>>> = plan.nodes().iter().map(|_| None).collect();
        for read in nodes {
            if let (Some(slot), Some(node)) = (by_index.get_mut(read.node), plan.nodes().get(read.node)) {
                *slot = Some(Indexed::new(&node.link, read));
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
            let Some(indexed) = self.nodes.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let key = node.path.rsplit('.').next().unwrap_or(&node.path).to_string();
            match (indexed, &node.link) {
                (Indexed::Forward(rows), Link::Forward { field }) => {
                    if let Some(related) = text_of(parent_row, field).and_then(|target| rows.get(target)) {
                        object.insert(key, self.record(index, related)?);
                    }
                }
                (Indexed::Back { children, capped }, Link::Back { .. }) => {
                    let Some(parent_id) = text_of(parent_row, "id") else {
                        continue;
                    };
                    if capped.contains(parent_id) {
                        continue;
                    }
                    let list = children.get(parent_id).map_or(&[][..], Vec::as_slice);
                    let list = list.iter().map(|child| self.record(index, child)).collect::<Result<Vec<_>, _>>()?;
                    object.insert(key, serde_json::Value::Array(list));
                }
                _ => {}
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

/// The condition of `find_on` after its checks of `filter`, `order` and `limit` (see `find_on`).
fn find_condition<'a>(
    schema: &Schema,
    definition: &'a Collection,
    authority: &Authority,
    collection: &CollectionName,
    filter: Option<&Expr>,
    order: &[OrderTerm],
    limit: Option<usize>,
) -> Result<Condition<'a>, QueryError> {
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
    condition_in(schema, definition, authority, collection, filter, order)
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
    let condition = find_condition(schema, definition, authority, collection, filter, order, limit)?;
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
        let schema = self.schema();
        self.with_reader(|conn| get_on(conn, &schema, authority, collection, id))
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
        let schema = self.schema();
        self.with_reader(|conn| find_on(conn, &schema, authority, collection, filter, order, limit))
    }

    /// The detail lines of `EXPLAIN QUERY PLAN` of the statement that `find_records` runs with these arguments (feature
    /// `test-support`): a test asserts that a read of a package searches an index.
    ///
    /// # Errors
    ///
    /// The checks of `find_on`, or a SQLite failure.
    #[cfg(feature = "test-support")]
    pub fn find_plan(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        limit: Option<usize>,
    ) -> Result<Vec<String>, QueryError> {
        use crate::database::{select_statement, storage};
        let schema = self.schema();
        let definition = definition(&schema, collection)?;
        let condition = find_condition(&schema, definition, authority, collection, filter, order, limit)?;
        let (text, params) = select_statement(&condition, Some(limit.unwrap_or(MAX_FIND_ROWS + 1)))?;
        self.with_reader(|conn| {
            // Allowed text built from a variable: the statement is the one that `find_on` runs, built by the query builder
            // with every value bound.
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
            let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get::<_, String>(3)).map_err(storage)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage)
        })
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
        let schema = self.schema();
        self.with_reader(|conn| {
            let rows = find_on(conn, &schema, authority, collection, filter, order, limit)?;
            expanded_on(conn, &schema, authority, collection, rows, plan)
        })
    }

    /// The groups of an aggregate of `collection` for `authority`: with a user, the read rule and the field read rules apply
    /// as for an `agg` frame; with full authority, none. A text group field groups by bytes: "Foo" and "foo" are two groups.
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
        let schema = self.schema();
        self.with_reader(|conn| aggregate_on(conn, &schema, authority, collection, filter, query))
    }

    /// The number of rows of `collection` that `authority` may read and that match `filter`, for each value of `field`: the
    /// first `limit` groups (1 to [`MAX_GROUPS`](crate::aggregate::MAX_GROUPS), clamped) in key order (null first, text
    /// by bytes), each with its count. A text value groups by bytes too: "Foo" and "foo" are two groups. With `after` (the
    /// last key of the page before), the groups after that key: after the null group they start at the first value that is
    /// not null.
    ///
    /// The checks are those of `aggregate_records` with `field` as its one group field and one `count` of rows: with a
    /// user, the read rule is in the one statement, so a row that the rule hides is never counted; a field with a read
    /// rule is refused for each authority. The name in the SQL text is the schema's own name of the field, never `field`.
    ///
    /// # Errors
    ///
    /// As `query_aggregate`, but never `TooManyGroups`; an `after` value that the field cannot compare is
    /// `invalid_expression`. The `after` bound adds nodes to `filter`, so a filter near the node limit can be
    /// `TooLarge` on a later page only.
    pub fn count_groups(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        field: &str,
        after: Option<&Scalar>,
        limit: usize,
    ) -> Result<Vec<(Scalar, u64)>, QueryError> {
        let schema = self.schema();
        let Some((name, _)) = definition(&schema, collection)?.fields.get_key_value(field) else {
            return Err(QueryError::InvalidAggregate(AggregateError::UnknownField { field: field.to_string() }));
        };
        let column = || Box::new(Expr::Field(name.clone()));
        // The null group comes first, and `> null` matches no row: the page after it starts at the first value.
        let bound = match after {
            None => None,
            Some(Scalar::Null) => Some(Expr::Not(Box::new(Expr::IsNull(column())))),
            Some(last) => Some(Expr::Gt(column(), Box::new(Expr::Value(last.clone())))),
        };
        let paged = bound.map(|bound| Expr::And(filter.cloned().into_iter().chain([bound]).collect()));
        let filter = paged.as_ref().or(filter);
        let measure = Measure { function: AggregateFn::Count, field: None, name: COUNT_MEASURE.to_string() };
        let query = AggregateQuery { group_by: vec![name.clone()], measures: vec![measure] };
        let snapshot = self.with_reader(|conn| aggregate_groups_on(conn, &schema, authority, collection, filter, &query, Some(limit)))?;
        snapshot
            .groups
            .into_iter()
            .map(|group| {
                let count = match group.values.get(COUNT_MEASURE) {
                    Some(Scalar::Int(count)) => u64::try_from(*count).ok(),
                    _ => None,
                };
                match (group.key.into_iter().next(), count) {
                    (Some(key), Some(count)) => Ok((key, count)),
                    _ => Err(QueryError::Storage("a count group has no key or no count".to_string())),
                }
            })
            .collect()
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
        let schema = self.schema();
        self.with_reader(|conn| expand_on(conn, &schema, authority, collection, rows, plan, ExpandLimits::default()))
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
                .map(|(collection, id)| match get_on(conn, &schema, &as_user, collection, id)? {
                    Some(_) => get_on(conn, &schema, &Authority::Full, collection, id),
                    None => Ok(None),
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expand::ExpandNode;

    const ROOTS: usize = 20_000;

    fn row(fields: &[(&str, String)]) -> Row {
        fields.iter().map(|(key, value)| ((*key).to_string(), Value::Text(value.clone()))).collect()
    }

    fn node(path: &str, collection: &str, link: Link) -> ExpandNode {
        ExpandNode { path: path.into(), parent: None, collection: CollectionName::parse(collection).unwrap(), link }
    }

    /// The object of each of many roots holds the right related rows: a forward node by id, a back list in the id order of
    /// the node's rows, a capped parent with no key, and a parent with no child with an empty list. The builder indexes
    /// each node once, so the roots do not search the node's rows.
    #[test]
    fn the_expand_object_of_many_roots_has_each_roots_own_related_rows() {
        let plan = ExpandPlan {
            nodes: vec![
                node("author", "demo/authors", Link::Forward { field: "author".into() }),
                node("comments_via_note", "demo/comments", Link::Back { field: "note".into() }),
            ],
        };
        let id = |prefix: &str, number: usize| format!("{prefix}{number:06}");
        let roots: Vec<Row> = (0..ROOTS).map(|n| row(&[("id", id("n", n)), ("author", id("a", n))])).collect();
        let authors = NodeRows { node: 0, rows: (0..ROOTS).map(|n| row(&[("id", id("a", n))])).collect(), capped: Vec::new() };
        // Two comments for each root but the last (none) and the first (capped); in id order.
        let comments: Vec<Row> = (1..ROOTS - 1)
            .flat_map(|n| (0..2).map(move |c| (n, c)))
            .map(|(n, c)| row(&[("id", format!("c{n:06}{c}")), ("note", id("n", n))]))
            .collect();
        let capped = vec![RowId::from(id("n", 0))];
        let nodes = [authors, NodeRows { node: 1, rows: comments, capped }];
        let related = Related::new(&plan, &nodes);
        for (n, root) in roots.iter().enumerate() {
            let object = related.of(None, root).unwrap();
            let author = object.get("author").and_then(|author| author.get("id")).and_then(serde_json::Value::as_str);
            assert_eq!(author, Some(id("a", n).as_str()), "the author of root {n}");
            let list: Option<Vec<&str>> = object
                .get("comments_via_note")
                .and_then(serde_json::Value::as_array)
                .map(|list| list.iter().filter_map(|comment| comment.get("id").and_then(serde_json::Value::as_str)).collect());
            let expected = match n {
                0 => None,
                n if n == ROOTS - 1 => Some(Vec::new()),
                n => Some(vec![format!("c{n:06}0"), format!("c{n:06}1")]),
            };
            let expected: Option<Vec<&str>> = expected.as_ref().map(|list| list.iter().map(String::as_str).collect());
            assert_eq!(list, expected, "the comments of root {n}");
        }
    }
}
