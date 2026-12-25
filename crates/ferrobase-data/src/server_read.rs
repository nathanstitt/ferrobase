//! The reads of server code: `db.get` and `db.find` of `ferrobase:server` (spec section 6.3), with full
//! authority or with the rules of a user. Each read gets its condition from `Database::condition`, the one
//! code path of the read rule (spec section 10.2): the rule is in the SQL `WHERE` of the one statement, so
//! a row that the rule refuses is never read, never counted toward a limit, and never matched by a filter.
use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;

use rusqlite::Connection;

use crate::{
    aggregate::{AggregateQuery, AggregateSnapshot},
    authority::Authority,
    database::{
        Condition, Database, EXPAND_KEY, FieldList, QueryError, ReadBound, ReadColumns, ReadOptionError, ReadShape, aggregate_on,
        condition_in, expand_on, field_list, projected, rows_by_ids, select_rows, select_rows_within,
    },
    expand::{ExpandError, ExpandLimits, ExpandPlan, Link, MAX_EXPANDED_BYTES, NodeRows},
    expr::Expr,
    names::{CollectionName, RowId},
    order::{CheckedOrder, Extent, OrderError, OrderTerm},
    scalar::{Row, Scalar, User, Value},
    schema::{Collection, MAX_SAFE_INTEGER_BYTES, Schema},
};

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
    /// The columns of each node with a field list, by index; `None` or no entry: the node returns every field.
    columns: &'a [Option<ReadColumns<'a>>],
}

/// The rows of one node, indexed once, so that the object of each parent row costs no search of the node's rows.
enum Indexed<'a> {
    /// The rows by id.
    Forward(HashMap<&'a str, &'a Row>),
    /// The rows by the value of the link field, each list in the id order of the node's rows. `expand_on` gives no
    /// capped parent, so each list is every readable child.
    Back(HashMap<&'a str, Vec<&'a Row>>),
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
                Indexed::Back(children)
            }
        }
    }
}

impl Related<'_> {
    fn new<'a>(plan: &'a ExpandPlan, nodes: &'a [NodeRows], columns: &'a [Option<ReadColumns<'a>>]) -> Related<'a> {
        let mut by_index: Vec<Option<Indexed<'a>>> = plan.nodes().iter().map(|_| None).collect();
        for read in nodes {
            if let (Some(slot), Some(node)) = (by_index.get_mut(read.node), plan.nodes().get(read.node)) {
                *slot = Some(Indexed::new(&node.link, read));
            }
        }
        Related { plan, nodes: by_index, columns }
    }

    /// The `expand` object of `parent_row`, a row of the node `parent` (`None`: the root): one key for each child node
    /// that was read, named by the last segment of its path. A forward node gives the related row, and no key for a link
    /// that is null or whose target the user may not read (the two look the same); a back node gives the list of the
    /// readable children, empty for none. A node that was left out gives no key: for a user, a node of a dependent
    /// collection. A read of server code never leaves a node out for its size, and never gives a part of a list (both are
    /// errors of `expand_on`), so an absent back key is never an empty or a part of a list.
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
                (Indexed::Back(children), Link::Back { .. }) => {
                    let Some(parent_id) = text_of(parent_row, "id") else {
                        continue;
                    };
                    let list = children.get(parent_id).map_or(&[][..], Vec::as_slice);
                    let list = list.iter().map(|child| self.record(index, child)).collect::<Result<Vec<_>, _>>()?;
                    object.insert(key, serde_json::Value::Array(list));
                }
                _ => {}
            }
        }
        Ok(object)
    }

    /// A related row as JSON, with its own `expand` when the plan goes deeper from its node. A node with a field list gives
    /// only the keys that its columns keep (the listed fields, `id`, `_version`); its link and rule columns stay in `row`,
    /// because `of` reads the link fields of the children from it.
    fn record(&self, index: usize, row: &Row) -> Result<serde_json::Value, QueryError> {
        let record = match self.columns.get(index).and_then(Option::as_ref) {
            Some(columns) => serde_json::to_value(row.iter().filter(|(key, _)| columns.keeps(key)).collect::<BTreeMap<_, _>>()),
            None => serde_json::to_value(row),
        };
        let mut record = record.map_err(|cause| QueryError::Internal(format!("a related row as JSON: {cause}")))?;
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
/// that the user may not read is nowhere in the answer. A node with a list in `shape.expand_fields` gives only its listed
/// fields, `id` and `_version` (ruling R5); its rows are projected before its link and rule columns are left out. The
/// nodes are read with the bounds of `limits`; a node above one is an error (`expand_on`), never left out.
///
/// # Errors
///
/// As `expand_on`; an unknown or duplicate name in a node's list, or a path with two lists (`invalid_request`); a path of
/// `shape.expand_fields` that `plan` does not hold (`Internal`: the plan is made from the same paths).
pub(crate) fn expanded_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    mut rows: Vec<Row>,
    plan: &ExpandPlan,
    (shape, limits): (&ReadShape, ExpandLimits),
) -> Result<Vec<Row>, QueryError> {
    check_reserved(schema, collection, plan)?;
    let lists = node_lists(schema, plan, &shape.expand_fields)?;
    let columns = lists
        .iter()
        .zip(plan.nodes())
        .enumerate()
        .map(|(index, (list, node))| {
            list.as_ref()
                .map(|list| Ok(ReadColumns::of_node(definition(schema, &node.collection)?, list, authority, plan, index)))
                .transpose()
        })
        .collect::<Result<Vec<_>, QueryError>>()?;
    let nodes = expand_on(conn, schema, authority, collection, &rows, plan, limits, &lists)?;
    let related = Related::new(plan, &nodes, &columns);
    for row in &mut rows {
        let object = related.of(None, row)?;
        row.insert(EXPAND_KEY.to_string(), Value::Json(serde_json::Value::Object(object)));
    }
    Ok(rows)
}

/// The field list of each node of `plan`, by index (`None`: every field), from the lists of `expand_fields` by path. Each
/// list is checked against the node's collection (`field_list`).
fn node_lists(schema: &Schema, plan: &ExpandPlan, expand_fields: &[(String, Vec<String>)]) -> Result<Vec<Option<FieldList>>, QueryError> {
    let mut lists: Vec<Option<FieldList>> = plan.nodes().iter().map(|_| None).collect();
    for (path, names) in expand_fields {
        // The plan is made from the paths of the same request, so a path that it does not hold is a fault of the server;
        // it is refused, never read as a full node.
        let not_in_plan = || QueryError::Internal("a field list names an expand path that the plan does not hold".into());
        let (index, node) = plan.nodes().iter().enumerate().find(|(_, node)| &node.path == path).ok_or_else(not_in_plan)?;
        let list = field_list(&node.collection, definition(schema, &node.collection)?, names)?;
        if lists.get_mut(index).ok_or_else(not_in_plan)?.replace(list).is_some() {
            return Err(QueryError::InvalidReadOption(ReadOptionError::PathTwice { path: node.path.clone() }));
        }
    }
    Ok(lists)
}

/// The definition of `collection`, or `UnknownCollection`.
fn definition<'a>(schema: &'a Schema, collection: &CollectionName) -> Result<&'a Collection, QueryError> {
    schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.clone()))
}

/// The most rows that one `find_records` returns. With no `limit`, a read of more rows is
/// `QueryError::TooManyRows`; a `limit` is 1 to this number.
pub const MAX_FIND_ROWS: usize = 10_000;

/// The rows of one read with a byte bound, and the first row that the bound left out.
#[derive(Debug, Clone, PartialEq)]
pub struct RowsWithin {
    /// The rows, in the order of the read, projected for the authority.
    pub rows: Vec<Row>,
    /// `Some` when the read stopped before the next row because of the byte bound; `None` when it stopped at the end of
    /// the rows or at `limit`.
    pub stop: Option<ByteStop>,
}

/// The first row that the byte bound left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteStop {
    /// Its id. A read in id order continues with `id >= next`.
    pub next: RowId,
    /// Its stored bytes. Above `max_bytes`, the row alone is larger than the bound.
    pub next_bytes: u64,
}

/// The query of `db.find` of server code: the filter, the order and the limit of `find_on`, the related records of
/// `expand`, and the shape options of the rows.
#[derive(Debug, Clone, Copy)]
pub struct FindQuery<'a> {
    /// The rows that match; `None`: every row that the authority may read.
    pub filter: Option<&'a Expr>,
    /// The order terms; empty: the order of `id`.
    pub order: &'a [OrderTerm],
    /// The most rows, 1 to [`MAX_FIND_ROWS`]; `None`: at most [`MAX_FIND_ROWS`], else `too_many_rows`.
    pub limit: Option<usize>,
    /// The related records of each row, under the key `expand`.
    pub expand: Option<&'a ExpandPlan>,
    /// The fields of the rows, the fields of the related rows and the byte bound.
    pub shape: &'a ReadShape,
}

/// `condition` with the columns of the field list `fields` (ruling R1, R4) and the link columns `links` (R6); with no
/// list, `condition` as it is (every field).
fn with_fields<'a>(
    condition: Condition<'a>,
    collection: &CollectionName,
    definition: &'a Collection,
    authority: &Authority,
    fields: Option<&[String]>,
    links: &[&str],
) -> Result<Condition<'a>, QueryError> {
    let Some(names) = fields else {
        return Ok(condition);
    };
    let list = field_list(collection, definition, names)?;
    Ok(condition.with_columns(ReadColumns::of(definition, &list, authority, links)))
}

/// Removes from each row the keys that the read selected but does not return (the rule and link columns). Call it after
/// the rows are projected: a field read rule needs those columns.
fn strip_rows(condition: &Condition<'_>, rows: &mut [Row]) {
    for row in rows {
        condition.columns().strip(row);
    }
}

/// The row `id` of `collection` as `authority` sees it, on `conn` (a reader's transaction, or the open
/// transaction of the writer). `None` when there is no such row, or when the read rule refuses it for the
/// user. A row is projected for the user (`project_row`), then keeps only the fields of `fields` with `id` and
/// `_version` (`None`: every field).
///
/// # Errors
///
/// An unknown collection; an unknown or duplicate name in `fields` (`invalid_request`); or a SQLite failure.
pub(crate) fn get_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    id: &RowId,
    (fields, memory_bytes): (Option<&[String]>, Option<NonZeroU64>),
) -> Result<Option<Row>, QueryError> {
    let definition = definition(schema, collection)?;
    let bound = default_bound(memory_bytes, READ_SHARE);
    // A bounded get is the one-row read of `select_rows_within` by its id, so the row is measured before it is copied.
    let by_id = bound.map(|_| Expr::Eq(Box::new(Expr::Field("id".into())), Box::new(Expr::Value(Scalar::Text(id.as_str().into())))));
    let condition = condition_in(schema, definition, authority, collection, by_id.as_ref(), CheckedOrder::ID)?;
    let condition = with_fields(condition, collection, definition, authority, fields, &[])?;
    let mut rows = match bound {
        Some(bound) => projected(definition, authority, rows_within(conn, collection, &condition, 1, bound)?),
        None => rows_by_ids(conn, collection, &condition, authority, &[id], |_| Ok(()))?,
    };
    strip_rows(&condition, &mut rows);
    Ok(rows.into_iter().next())
}

/// The part of the call memory that the rows of one read may take with no `maxBytes` (owner answer O3): the answer is
/// held as JSON text and as JS strings at one time, and a JS string can take 2 bytes for each UTF-8 byte.
const READ_SHARE: u64 = 4;

/// The part of the call memory that the root rows, and the related rows, of a find with `expand` may each take (ruling
/// T8-a), so that the two together stay in [`READ_SHARE`].
const EXPAND_SHARE: u64 = 8;

/// `memory_bytes / share`, at least 1; `None` with no call memory.
fn memory_share(memory_bytes: Option<NonZeroU64>, share: u64) -> Option<NonZeroU64> {
    memory_bytes.map(|memory| NonZeroU64::new(memory.get() / share).unwrap_or(NonZeroU64::MIN))
}

/// The default bound of a read with no `maxBytes`: `memory_bytes / share`; `None` with no call memory.
fn default_bound(memory_bytes: Option<NonZeroU64>, share: u64) -> Option<ReadBound> {
    memory_share(memory_bytes, share).map(|bytes| ReadBound::Default { bytes, share })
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
    let shape = ReadShape::default();
    find_shaped_on(conn, schema, authority, collection, &FindQuery { filter, order, limit, expand: None, shape: &shape })
}

/// `find_on` with the related records of `query.expand` (`expanded_on`) and the field list `query.shape.fields`: each row
/// is projected for `authority` first (a field read rule judges the same row as in a read with no list, ruling R4), then
/// keeps only the listed fields, `id`, `_version` and `expand`. The root row also selects the forward link fields of
/// the plan (ruling R6), which it does not return unless they are listed. With a byte bound, each row is measured on the
/// stored bytes of the selected columns before it is copied (R7). The bound is `query.shape.max_bytes`, else a share of
/// `query.shape.memory_bytes` (`find_bounds`).
///
/// The byte bound is checked row by row while the rows are read, and the row count of a find with no `limit` after the
/// read: so a find whose rows pass both gives `result_too_large` when the rows pass the bytes before `MAX_FIND_ROWS` + 1
/// rows, and `too_many_rows` when not.
///
/// # Errors
///
/// As `find_on`; an unknown or duplicate name in `query.shape.fields` (`invalid_request`); `query.shape.expand_fields`
/// with no `query.expand` (`Internal`); a `max_bytes` outside 1 to 2^53 - 1, with `query.expand`, or above
/// `memory_bytes` (`invalid_request`); rows past the byte bound (`result_too_large`); and the errors of `expanded_on`.
pub(crate) fn find_shaped_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    query: &FindQuery<'_>,
) -> Result<Vec<Row>, QueryError> {
    let FindQuery { filter, order, limit, expand, shape } = *query;
    if expand.is_none() && !shape.expand_fields.is_empty() {
        // The dispatch makes the plan from the same paths, so this is a fault of the server; it is refused, never ignored.
        return Err(QueryError::Internal("field lists of expand paths with no expand".into()));
    }
    let bounds = find_bounds(shape, expand.is_some())?;
    let definition = definition(schema, collection)?;
    let condition = find_condition(schema, definition, authority, collection, filter, order, limit)?;
    let links = expand.map_or_else(Vec::new, |plan| plan.link_fields(None));
    let condition = with_fields(condition, collection, definition, authority, shape.fields.as_deref(), &links)?;
    // With no limit, one row more than the most tells a full result from one that is too large.
    let bound = limit.unwrap_or(MAX_FIND_ROWS + 1);
    let rows = match bounds.root {
        Some(bytes) => rows_within(conn, collection, &condition, bound, bytes)?,
        None => select_rows(conn, collection, &condition, Some(bound))?,
    };
    if limit.is_none() && rows.len() > MAX_FIND_ROWS {
        tracing::debug!(collection = %collection, limit = MAX_FIND_ROWS, "a read of server code has too many rows");
        return Err(QueryError::TooManyRows { limit: MAX_FIND_ROWS });
    }
    let rows = projected(definition, authority, rows);
    let mut rows = match expand {
        Some(plan) => {
            let limits = ExpandLimits { bytes: bounds.related, ..ExpandLimits::default() };
            expanded_on(conn, schema, authority, collection, rows, plan, (shape, limits))?
        }
        None => rows,
    };
    strip_rows(&condition, &mut rows);
    Ok(rows)
}

/// The byte bounds of one find of server code.
struct FindBounds {
    /// The bound of the stored bytes of the root rows; `None`: no bound (a read of Rust code with no `max_bytes`).
    root: Option<ReadBound>,
    /// The bound of the related rows of all expand paths, as JSON (`ExpandLimits::bytes`).
    related: usize,
}

/// The bounds of a find with `shape` (owner answer O3, ruling T8-a and its owner change). With no expand plan: the root
/// rows are bounded by `max_bytes`, else by a quarter of the call memory. With a plan (no `max_bytes`, ruling R8): the
/// root rows by an eighth of it, and the related rows by an eighth of it, at most [`MAX_EXPANDED_BYTES`]. With no call
/// memory, only `max_bytes` and `MAX_EXPANDED_BYTES` bound the read.
fn find_bounds(shape: &ReadShape, with_expand: bool) -> Result<FindBounds, QueryError> {
    let explicit = checked_max_bytes(shape.max_bytes, with_expand, shape.memory_bytes)?;
    let share = if with_expand { EXPAND_SHARE } else { READ_SHARE };
    let root = explicit.map(ReadBound::MaxBytes).or_else(|| default_bound(shape.memory_bytes, share));
    let related = memory_share(shape.memory_bytes, EXPAND_SHARE)
        .map_or(MAX_EXPANDED_BYTES, |bytes| usize::try_from(bytes.get()).unwrap_or(usize::MAX).min(MAX_EXPANDED_BYTES));
    Ok(FindBounds { root, related })
}

/// The `maxBytes` of a find, checked (rulings R8, R10, owner answer O3): an integer from 1 to 2^53 - 1, never with an
/// expand plan, and at most the call memory `memory_bytes` when it is known. The JS half refuses a value that is not a
/// number and `maxBytes` with `expand` before it sends; this is the second layer.
fn checked_max_bytes(
    max_bytes: Option<u64>,
    with_expand: bool,
    memory_bytes: Option<NonZeroU64>,
) -> Result<Option<NonZeroU64>, QueryError> {
    let Some(bytes) = max_bytes else {
        return Ok(None);
    };
    let range = || QueryError::InvalidReadOption(ReadOptionError::MaxBytesRange { max: MAX_SAFE_INTEGER_BYTES });
    let bytes = NonZeroU64::new(bytes).filter(|bytes| bytes.get() <= MAX_SAFE_INTEGER_BYTES).ok_or_else(range)?;
    if with_expand {
        return Err(QueryError::InvalidReadOption(ReadOptionError::MaxBytesWithExpand));
    }
    if let Some(memory) = memory_bytes.filter(|memory| bytes > *memory) {
        return Err(QueryError::InvalidReadOption(ReadOptionError::MaxBytesAboveMemory { memory_bytes: memory.get() }));
    }
    Ok(Some(bytes))
}

/// The rows of `condition`, at most `limit`, while the sum of their stored bytes is at most `bound` (ruling R7: the
/// columns that the statement selects). A row that does not fit is `ResultTooLarge` with `bound` (R9), never a part of
/// the rows; the error does not name the row.
fn rows_within(
    conn: &Connection,
    collection: &CollectionName,
    condition: &Condition<'_>,
    limit: usize,
    bound: ReadBound,
) -> Result<Vec<Row>, QueryError> {
    let RowsWithin { rows, stop } = select_rows_within(conn, collection, condition, limit, bound.bytes())?;
    match stop {
        Some(stop) => Err(QueryError::ResultTooLarge { bound, next_bytes: stop.next_bytes }),
        None => Ok(rows),
    }
}

/// `find_on` with a byte bound: the rows in order while the sum of their stored bytes is at most `max_bytes`, at most
/// `limit` rows. The read rule is in the SQL, so a row that the rule refuses is never read, measured or named. A row is
/// measured on its stored columns (also a column that a field read rule then hides) before it is copied; the rows are
/// then projected for `authority`.
///
/// # Errors
///
/// As `find_on` with a `limit`: a `limit` of 0 or above [`MAX_FIND_ROWS`] is `invalid_order`.
pub(crate) fn find_on_within(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    filter: Option<&Expr>,
    order: &[OrderTerm],
    (limit, max_bytes): (usize, NonZeroU64),
) -> Result<RowsWithin, QueryError> {
    let definition = definition(schema, collection)?;
    let condition = find_condition(schema, definition, authority, collection, filter, order, Some(limit))?;
    let RowsWithin { rows, stop } = select_rows_within(conn, collection, &condition, limit, max_bytes)?;
    Ok(RowsWithin { rows: projected(definition, authority, rows), stop })
}

/// A stored row as a user reads it (`None`: no row, or a row that the user cannot read), and its `_version`.
pub(crate) type VersionedRow = (Option<Row>, Option<i64>);

impl Database {
    /// `db.get` of server code outside a transaction: `get_on` on a reader connection.
    ///
    /// # Errors
    ///
    /// An unknown collection, or a SQLite failure.
    pub fn get_record(&self, authority: &Authority, collection: &CollectionName, id: &RowId) -> Result<Option<Row>, QueryError> {
        self.get_record_shaped(authority, collection, id, None, None)
    }

    /// `get_record` with a field list: the row keeps the fields of `fields`, `id` and `_version` (`None`: every field).
    /// With `memory_bytes` (the memory limit of the server code call that reads), the stored bytes of the selected columns
    /// are at most a quarter of it (owner answer O3).
    ///
    /// # Errors
    ///
    /// An unknown collection; an unknown or duplicate name in `fields` (`invalid_request`); a row above the bound
    /// (`result_too_large`); or a SQLite failure.
    pub fn get_record_shaped(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        id: &RowId,
        fields: Option<&[String]>,
        memory_bytes: Option<NonZeroU64>,
    ) -> Result<Option<Row>, QueryError> {
        let schema = self.schema();
        self.with_reader(|conn| get_on(conn, &schema, authority, collection, id, (fields, memory_bytes)))
    }

    /// `db.find` of server code with its options outside a transaction: `find_shaped_on` on a reader connection, so the
    /// rows and the related rows come from one read transaction.
    ///
    /// # Errors
    ///
    /// As `find_shaped_on`.
    pub fn find_records_shaped(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        query: &FindQuery<'_>,
    ) -> Result<Vec<Row>, QueryError> {
        let schema = self.schema();
        self.with_reader(|conn| find_shaped_on(conn, &schema, authority, collection, query))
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

    /// `find_records` with a byte bound: the rows in order while the sum of their stored bytes is at most `max_bytes`,
    /// at most `limit` rows (1 to `MAX_FIND_ROWS`). A row is measured before it is copied, so the rows that the read
    /// copies hold at most `max_bytes` (SQLite still loads the row that does not fit).
    ///
    /// # Errors
    ///
    /// As `find_on` with a `limit`.
    pub fn find_records_within(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        limit: usize,
        max_bytes: NonZeroU64,
    ) -> Result<RowsWithin, QueryError> {
        let schema = self.schema();
        self.with_reader(|conn| find_on_within(conn, &schema, authority, collection, filter, order, (limit, max_bytes)))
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

    /// The related rows of `rows` along `plan`, for `authority`, with `ExpandLimits::default()` and no `only` filter.
    ///
    /// # Errors
    ///
    /// A plan that does not fit the schema and `collection` (`invalid_expand`); a node above a bound of the limits
    /// (`QueryError::ExpandTooLarge`); or a SQLite failure.
    pub fn expand_records(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        rows: &[Row],
        plan: &ExpandPlan,
    ) -> Result<Vec<NodeRows>, QueryError> {
        let schema = self.schema();
        self.with_reader(|conn| expand_on(conn, &schema, authority, collection, rows, plan, ExpandLimits::default(), &[]))
    }

    /// The stored rows of `ids` as `user` reads them, from one read transaction. `None` for an id with no row, and for
    /// a row that the read rule refuses to `user`: code that gets these rows learns of a hidden row what it learns of a
    /// row that does not exist (no existence oracle, spec section 9.1). The guards do not call it: they get `old` by
    /// the batch rule from `Database::guard_read`, which reads the stored rows with their versions.
    ///
    /// Each row holds every field, with no field read rule applied (a guard is server code). Never give these rows
    /// to code that acts as a user, and never send them to a client: a row for a user comes from `get_record` or
    /// `find_records` with [`Authority::User`].
    ///
    /// # Errors
    ///
    /// An unknown collection, or a SQLite failure.
    pub fn stored_rows(&self, user: &User, ids: &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError> {
        self.stored_rows_full(user, ids)
    }

    /// [`Database::stored_rows`] with the `_version` of each row in the same read transaction: `None` for no row and for
    /// a row that `user` cannot read, so a version says nothing of a hidden row. The version goes only to the version
    /// check of the writer (`crate::write_guard::check_guard_read`), which compares it with the row as `user` reads it in
    /// the transaction.
    pub(crate) fn stored_rows_versioned(&self, user: &User, ids: &[(CollectionName, RowId)]) -> Result<Vec<VersionedRow>, QueryError> {
        let rows = self.stored_rows_full(user, ids)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let version = row.as_ref().and_then(|row| match row.get("_version") {
                    Some(Value::Int(version)) => Some(*version),
                    _ => None,
                });
                (row, version)
            })
            .collect())
    }

    /// The rows of [`Database::stored_rows`], from one read transaction.
    fn stored_rows_full(&self, user: &User, ids: &[(CollectionName, RowId)]) -> Result<Vec<Option<Row>>, QueryError> {
        let schema = self.schema();
        let as_user = Authority::User(user.clone());
        // The user's read decides (the read rule in the SQL of a read, as `db.as(user).get` has it); the full read gives
        // the row with every field. Both are reads, so each error is the read's own `QueryError`.
        self.with_reader(|conn| {
            ids.iter()
                .map(|(collection, id)| match get_on(conn, &schema, &as_user, collection, id, (None, None))? {
                    Some(_) => get_on(conn, &schema, &Authority::Full, collection, id, (None, None)),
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
    /// the node's rows, and a parent with no child with an empty list. The builder indexes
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
        // Two comments for each root but the last (none); in id order.
        let comments: Vec<Row> = (0..ROOTS - 1)
            .flat_map(|n| (0..2).map(move |c| (n, c)))
            .map(|(n, c)| row(&[("id", format!("c{n:06}{c}")), ("note", id("n", n))]))
            .collect();
        let nodes = [authors, NodeRows { node: 1, rows: comments, capped: Vec::new() }];
        let related = Related::new(&plan, &nodes, &[]);
        for (n, root) in roots.iter().enumerate() {
            let object = related.of(None, root).unwrap();
            let author = object.get("author").and_then(|author| author.get("id")).and_then(serde_json::Value::as_str);
            assert_eq!(author, Some(id("a", n).as_str()), "the author of root {n}");
            let list: Option<Vec<&str>> = object
                .get("comments_via_note")
                .and_then(serde_json::Value::as_array)
                .map(|list| list.iter().filter_map(|comment| comment.get("id").and_then(serde_json::Value::as_str)).collect());
            let expected = match n {
                n if n == ROOTS - 1 => Some(Vec::new()),
                n => Some(vec![format!("c{n:06}0"), format!("c{n:06}1")]),
            };
            let expected: Option<Vec<&str>> = expected.as_ref().map(|list| list.iter().map(String::as_str).collect());
            assert_eq!(list, expected, "the comments of root {n}");
        }
    }
}
