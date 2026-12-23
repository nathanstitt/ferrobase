//! A page of an ordered read with a start after a row (the `records/query` route of the remote command line): the
//! rows of the filter AND [`page_after_range`] of the last row of the page before, in the order (then `id`), at most
//! `limit` of them, and whether more rows follow.
use serde::{Deserialize, Serialize};

use super::{Database, QueryError, projected, read_seq, select_rows};
use crate::{
    authority::Authority,
    expr::{Expr, ExprError, MAX_NODES},
    names::{CollectionName, RowId},
    order::{Direction, Extent, MAX_LIMIT, Nulls, OrderError, OrderTerm},
    scalar::{Row, Scalar, User},
};

/// The start of a page: the order values and the id of the last row of the page before. The rows of the next page
/// sort strictly after it. JSON form: `{"values": [7, null], "id": "..."}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageAfter {
    /// The value of each order term in that row, in term order, as the user read it (null for a hidden value).
    pub values: Vec<Scalar>,
    /// The id of that row.
    pub id: RowId,
}

/// One page of `Database::query_page`.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// The rows of the page, in the order, projected for the user.
    pub rows: Vec<Row>,
    /// The sequence number of the last commit that the rows include.
    pub seq: u64,
    /// True when more rows follow the last row of the page.
    pub more: bool,
}

/// The rows that sort strictly after `after` in the full order: the terms of `order`, then `id` ascending. An `Or`
/// with one `And` for each term and one for `id`: each earlier term equal to its value (`IsNull` for a null value),
/// and this term after its value by its direction and `nulls` (null sorts as in [`crate::window_range`]). A term whose
/// value is null with `nulls: last` has no value after it, so it adds no `And`.
///
/// It names the plain fields: a query masks a field with a read rule (`Collection::query_sql`), so a hidden value is
/// null in the range as in the order. A value that `after` does not have is null; `Database::query_page` refuses such
/// a start before it builds the range.
#[must_use]
pub fn page_after_range(order: &[OrderTerm], after: &PageAfter) -> Expr {
    let field = |name: &str| Box::new(Expr::Field(name.to_string()));
    let value_of = |index: usize| after.values.get(index).cloned().unwrap_or(Scalar::Null);
    let equal = |term: &OrderTerm, value: Scalar| match value {
        Scalar::Null => Expr::IsNull(field(&term.field)),
        value => Expr::Eq(field(&term.field), Box::new(Expr::Value(value))),
    };
    let mut options = Vec::with_capacity(order.len() + 1);
    for (index, term) in order.iter().enumerate() {
        let Some(later) = later_than(term, value_of(index)) else { continue };
        let mut parts: Vec<Expr> = order[..index].iter().enumerate().map(|(earlier, term)| equal(term, value_of(earlier))).collect();
        parts.push(later);
        options.push(Expr::And(parts));
    }
    let mut parts: Vec<Expr> = order.iter().enumerate().map(|(index, term)| equal(term, value_of(index))).collect();
    parts.push(Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(after.id.as_str().to_owned())))));
    options.push(Expr::And(parts));
    Expr::Or(options)
}

/// The values of `term` that sort strictly after `value`; none when no value does (a null value with `nulls: last`).
/// Null sorts before every value with `nulls: first` and after every value with `nulls: last`, in both directions.
fn later_than(term: &OrderTerm, value: Scalar) -> Option<Expr> {
    let field = || Box::new(Expr::Field(term.field.clone()));
    if matches!(value, Scalar::Null) {
        return match term.nulls {
            Nulls::First => Some(Expr::Not(Box::new(Expr::IsNull(field())))),
            Nulls::Last => None,
        };
    }
    let value = Box::new(Expr::Value(value));
    let after = match term.direction {
        Direction::Asc => Expr::Gt(field(), value),
        Direction::Desc => Expr::Lt(field(), value),
    };
    Some(match term.nulls {
        Nulls::First => after,
        Nulls::Last => Expr::Or(vec![after, Expr::IsNull(field())]),
    })
}

impl Database {
    /// A page of an ordered read (spec section 6, for the remote command line): the rows of `collection` that the
    /// read rule lets `user` see and that match `filter`, in the order of `order` then `id`, from the first row after
    /// `after` (from the start with none), at most `limit` of them, projected for `user`. `more` is true when a row
    /// follows the last row of the page. The filter and the order are checked as in `query_ordered` (with
    /// [`Extent::All`]); the range of `after` ([`page_after_range`]) comes from the server, so it does not go through
    /// `check_filter`, and a field with a read rule is masked in it as in the filter: a hidden value is null. `seq` and
    /// the rows come from one read transaction.
    ///
    /// # Errors
    ///
    /// An unknown collection; a filter that `check_filter` refuses, or that with the range passes the node limit of
    /// a tree or the bound-value budget (`QueryError::InvalidExpression`); an order that `check_order` refuses, a
    /// `limit` outside 1 to [`MAX_LIMIT`], or an `after` with no value of the field's kind for each term
    /// (`QueryError::InvalidOrder`); or a SQLite failure.
    pub fn query_page(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        after: Option<&PageAfter>,
        limit: usize,
    ) -> Result<Page, QueryError> {
        if limit == 0 || limit > MAX_LIMIT {
            return Err(QueryError::InvalidOrder(OrderError::Limit { limit, max: MAX_LIMIT }));
        }
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let definition = Self::definition(&schema, collection)?;
        if let Some(filter) = filter {
            definition.check_filter_for(filter, authority).map_err(QueryError::InvalidExpression)?;
        }
        let checked = definition.checked_order(order, &Extent::All, authority).map_err(QueryError::InvalidOrder)?;
        let combined = match after {
            None => filter.cloned(),
            Some(after) => {
                definition.check_after(order, &after.values).map_err(QueryError::InvalidOrder)?;
                let range = page_after_range(order, after);
                Some(match filter {
                    Some(filter) => Expr::And(vec![filter.clone(), range]),
                    None => range,
                })
            }
        };
        if combined.as_ref().is_some_and(|tree| tree.node_count() > MAX_NODES) {
            return Err(QueryError::InvalidExpression(ExprError::TooLarge));
        }
        let condition = Self::condition(&schema, definition, authority, collection, combined.as_ref(), checked)?;
        let (rows, seq) = self.with_reader(|conn| {
            // The first read of the transaction fixes its snapshot; the rows come from the same one.
            let seq = read_seq(conn)?;
            // One row more than the limit tells a last page from a page that more rows follow.
            let rows = select_rows(conn, collection, &condition, Some(limit.saturating_add(1)))?;
            Ok((rows, seq))
        })?;
        let mut rows = projected(definition, authority, rows);
        let more = rows.len() > limit;
        rows.truncate(limit);
        tracing::debug!(collection = %collection, terms = order.len(), rows = rows.len(), more, seq, "page read");
        Ok(Page { rows, seq, more })
    }
}
