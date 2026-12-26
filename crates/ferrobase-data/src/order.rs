//! Ordered and limited queries (spec section 6): order terms, the window of an ordered query, and the
//! range of a window's end value as a condition of the expression tree.
//!
//! A window is every matching row from the start of the order through an end value of the FIRST order
//! term, ties included. The other terms and `id` only order the rows. The live window is the
//! subscription's filter AND [`window_range`] of the end value, so the change feed needs nothing else.
//!
//! One order everywhere: the SQL `ORDER BY` of a query and [`compare_rows`] give the
//! same order (the order differential test proves it), and it is the order of TanStack DB with
//! `stringSort: 'lexical'`, except for one accepted difference in text (see [`compare_rows`]).
use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::{
    authority::Authority,
    expr::{Expr, compare},
    scalar::{Row, Scalar, User},
    schema::{Collection, Field, FieldType},
};

/// The most terms that an order can have.
pub const MAX_ORDER_TERMS: usize = 3;

/// The largest `limit` of an ordered query.
pub const MAX_LIMIT: usize = 1_000;

/// One term of an order. JSON form: `{"field": "title", "direction": "asc", "nulls": "first"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderTerm {
    /// The field: `id` or a field of the collection that is not a `json` field.
    pub field: String,
    /// Ascending or descending.
    pub direction: Direction,
    /// Where null sorts: before every value or after every value, in both directions.
    pub nulls: Nulls,
}

/// The order terms of the server code (`db.find({ orderBy })`): a term with no `nulls` sorts null first, as the TanStack
/// default and the examples of the server-code spec do. The wire `sub` frame of the sync protocol keeps `nulls` required
/// (the serde form of [`OrderTerm`]).
///
/// # Errors
///
/// A value that is not a list of order terms.
pub fn server_code_order(value: &serde_json::Value) -> Result<Vec<OrderTerm>, serde_json::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Term {
        field: String,
        direction: Direction,
        nulls: Option<Nulls>,
    }
    let terms: Vec<Term> = ferrobase_json::from_value(value.clone())?;
    Ok(terms
        .into_iter()
        .map(|term| OrderTerm { field: term.field, direction: term.direction, nulls: term.nulls.unwrap_or(Nulls::First) })
        .collect())
}

/// The direction of an order term.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Smallest first.
    Asc,
    /// Largest first.
    Desc,
}

/// Where null sorts in an order term.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Nulls {
    /// Before every value.
    First,
    /// After every value.
    Last,
}

/// How far an ordered query reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Extent {
    /// Every matching row: an open window.
    All,
    /// The first `limit` rows and the tie of the last one's first-term value. The end value is the
    /// first-term value of the `limit`-th row; with fewer rows the window is open.
    Limit(usize),
    /// Every matching row whose first-term value is at or before this end value in the order.
    Until(Scalar),
}

/// The end of a window.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowEnd {
    /// No end: the window holds every matching row.
    Open,
    /// The end value of the first order term. The window holds every matching row at or before it.
    Until(Scalar),
}

/// The window of a live ordered subscription, as the server keeps it after the snapshot: the order and
/// the end that the snapshot fixed. `Database::query_window` and `Database::query_window_ids` build the
/// range (`window_range`) from it themselves, apart from the client's filter: the client's filter goes
/// through `Collection::check_filter`, the range does not, because its operators come from the server.
/// They check the order and the end value (`Collection::check_order`) at each call.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// The order terms: 1 to [`MAX_ORDER_TERMS`].
    pub order: Vec<OrderTerm>,
    /// The end of the window. It never changes after the snapshot.
    pub end: WindowEnd,
}

impl Window {
    /// The extent that reads the same rows as this window: [`Extent::All`] for an open window, else
    /// [`Extent::Until`] of the end value.
    #[must_use]
    pub fn extent(&self) -> Extent {
        match &self.end {
            WindowEnd::Open => Extent::All,
            WindowEnd::Until(value) => Extent::Until(value.clone()),
        }
    }
}

/// An order that `Collection::check_order` accepted: the only form in which order terms reach the SQL
/// text of a query (`Collection::query_sql`). Each term names `id` or a field of the collection's
/// validated schema, so its quoted name is safe in SQL text. Only `Collection::checked_order` makes one
/// with terms; [`CheckedOrder::ID`] has none (the id order).
#[derive(Debug, Clone, Copy)]
pub(crate) struct CheckedOrder<'a> {
    terms: &'a [OrderTerm],
}

impl<'a> CheckedOrder<'a> {
    /// No order term: the rows come in id order.
    pub(crate) const ID: CheckedOrder<'static> = CheckedOrder { terms: &[] };

    /// The terms.
    pub(crate) fn terms(self) -> &'a [OrderTerm] {
        self.terms
    }

    /// The first term, if there is one.
    pub(crate) fn first(self) -> Option<&'a OrderTerm> {
        self.terms.first()
    }

    /// The first term alone, as a checked order (none for the id order).
    pub(crate) fn first_term(self) -> CheckedOrder<'a> {
        CheckedOrder { terms: self.terms.get(..1).unwrap_or_default() }
    }
}

/// The result of an ordered query.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderedSnapshot {
    /// The rows of the window, in the order, projected for the user.
    pub rows: Vec<Row>,
    /// The sequence number of the last commit that the rows include.
    pub seq: u64,
    /// The end of the window.
    pub end: WindowEnd,
}

/// Why an order, a `limit` or an `until` value was refused. Its code is `invalid_order`. A message
/// names a field and a number, never a row value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OrderError {
    /// The order has no term.
    #[error("an order needs at least one term")]
    NoTerms,
    /// The order has more than `limit` terms.
    #[error("an order has at most {limit} terms")]
    TooManyTerms {
        /// The most terms ([`MAX_ORDER_TERMS`]).
        limit: usize,
    },
    /// A term names a field that the collection does not have.
    #[error("unknown field \"{field}\" in the order")]
    UnknownField {
        /// The field.
        field: String,
    },
    /// A term names a `json` field.
    #[error("field \"{field}\" is a json field; it cannot order rows")]
    NotOrderable {
        /// The field.
        field: String,
    },
    /// A term names a field that the user can read in no row (`Collection::statically_hidden`).
    #[error("field \"{field}\" is not readable for this user; an order cannot name it")]
    HiddenField {
        /// The field.
        field: String,
    },
    /// Two terms name the same field.
    #[error("field \"{field}\" is in the order twice")]
    DuplicateField {
        /// The field.
        field: String,
    },
    /// The `limit` is 0 or above `max`.
    #[error("the limit {limit} is out of range; it must be 1 to {max}")]
    Limit {
        /// The limit that was given.
        limit: usize,
        /// The largest limit ([`MAX_LIMIT`]).
        max: usize,
    },
    /// The `until` value is of a kind that the first term's field cannot hold.
    #[error("the until value does not fit the field \"{field}\"")]
    UntilKind {
        /// The first term's field.
        field: String,
    },
    /// The start of a page (`Database::query_page`) has not one value for each term.
    #[error("the start of the page has {values} values; the order has {terms} terms")]
    AfterCount {
        /// The terms of the order.
        terms: usize,
        /// The values of the start.
        values: usize,
    },
    /// A value of the start of a page is of a kind that its term's field cannot hold.
    #[error("the start value of field \"{field}\" does not fit the field")]
    AfterKind {
        /// The term's field.
        field: String,
    },
    /// The `limit` of a read of server code (`Database::find_records`) is 0 or above `max`.
    #[error("the limit is out of range; it must be 1 to {max}")]
    LimitOutOfRange {
        /// The largest limit ([`crate::MAX_FIND_ROWS`]).
        max: usize,
    },
}

/// The range of a window as a condition on the first term's field `f`: the rows at or before `end`
/// in the term's order (spec section 6, the table):
///
/// | Direction, nulls | `end` not null | `end` null |
/// |---|---|---|
/// | asc, first | `or(is_null(f), lte(f, end))` | `is_null(f)` |
/// | asc, last | `lte(f, end)` | true |
/// | desc, first | `or(is_null(f), gte(f, end))` | `is_null(f)` |
/// | desc, last | `gte(f, end)` | true |
///
/// It names the plain field: a query masks a field with a read rule (`Collection::query_sql`), and the
/// in-memory path masks it with `Collection::masked_filter`, so a hidden value is null in both.
#[must_use]
pub fn window_range(term: &OrderTerm, end: &Scalar) -> Expr {
    let field = || Box::new(Expr::Field(term.field.clone()));
    let is_null = || Expr::IsNull(field());
    if matches!(end, Scalar::Null) {
        return match term.nulls {
            Nulls::First => is_null(),
            Nulls::Last => Expr::And(Vec::new()),
        };
    }
    let value = Box::new(Expr::Value(end.clone()));
    let bound = match term.direction {
        Direction::Asc => Expr::Lte(field(), value),
        Direction::Desc => Expr::Gte(field(), value),
    };
    match term.nulls {
        Nulls::First => Expr::Or(vec![is_null(), bound]),
        Nulls::Last => bound,
    }
}

/// The filter of a window: `filter AND window_range(order[0], end)`; the filter alone for an open
/// window or an empty order. `None` when there is neither.
#[must_use]
pub fn effective_filter(filter: Option<&Expr>, order: &[OrderTerm], end: &WindowEnd) -> Option<Expr> {
    let range = match (order.first(), end) {
        (Some(first), WindowEnd::Until(value)) => window_range(first, value),
        _ => return filter.cloned(),
    };
    Some(match filter {
        Some(filter) => Expr::And(vec![filter.clone(), range]),
        None => range,
    })
}

/// The value of `field` in `row`; null for a missing field (a projected row lacks a hidden field) and
/// for a `json` value (no order term names one).
fn term_value(row: &Row, field: &str) -> Scalar {
    row.get(field).and_then(|value| Scalar::try_from(value).ok()).unwrap_or(Scalar::Null)
}

/// The order of two values for one term. Null is before every value when the term's `nulls` is
/// `first`, else after, in both directions.
fn compare_term(term: &OrderTerm, a: &Row, b: &Row) -> Ordering {
    let (x, y) = (term_value(a, &term.field), term_value(b, &term.field));
    let null_side = match term.nulls {
        Nulls::First => Ordering::Less,
        Nulls::Last => Ordering::Greater,
    };
    match (&x, &y) {
        (Scalar::Null, Scalar::Null) => Ordering::Equal,
        (Scalar::Null, _) => null_side,
        (_, Scalar::Null) => null_side.reverse(),
        // A STRICT column holds one kind, so `None` (two kinds, or NaN, which SQLite stores as NULL)
        // does not occur for stored rows.
        _ => {
            let order = compare(&x, &y).unwrap_or(Ordering::Equal);
            match term.direction {
                Direction::Asc => order,
                Direction::Desc => order.reverse(),
            }
        }
    }
}

/// The order of two rows: the terms in turn, then `id` ascending. The in-memory form of the `ORDER BY`
/// of `Collection::query_sql`. Give it the rows as the user sees them (projected): a missing field is
/// null, as a hidden field is in the SQL (its masked column).
///
/// - Numbers (`int`, `real`, `date`, `bool` as 0 and 1) compare by value; `-0.0` equals `0.0`.
/// - Text (`text`, `enum`, `relation`, `id`) compares by UTF-8 bytes, which is Unicode code point
///   order and SQLite's `COLLATE BINARY`. It is not a locale order: `"B" < "a"`.
///
/// KNOWN AND ACCEPTED DIFFERENCE (open decision 1 of the spec; do not "fix" one side alone):
/// JavaScript's `<`, which TanStack DB's `stringSort: 'lexical'` uses, compares UTF-16 code units. That
/// is the same order except between a character from U+E000 to U+FFFF and a character above U+FFFF
/// (most emoji): code point order puts U+FFFD first, UTF-16 puts U+1F600 first. A test in
/// `tests/order.rs` pins this.
#[must_use]
pub fn compare_rows(order: &[OrderTerm], a: &Row, b: &Row) -> Ordering {
    order
        .iter()
        .map(|term| compare_term(term, a, b))
        .find(|order| *order != Ordering::Equal)
        .unwrap_or_else(|| compare(&term_value(a, "id"), &term_value(b, "id")).unwrap_or(Ordering::Equal))
}

/// True when the field can hold `value` as a window's end value: a value of its kind, or null where
/// the field can read as null (a nullable field, or a field with a read rule, which is null where it is
/// hidden).
fn until_fits(field: &Field, value: &Scalar) -> bool {
    match (&field.field_type, value) {
        (_, Scalar::Null) => field.nullable() || field.read.is_some(),
        (FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. } | FieldType::File(_) | FieldType::Yjs(_), Scalar::Text(_))
        | (FieldType::Int | FieldType::Date, Scalar::Int(_))
        | (FieldType::Real, Scalar::Int(_) | Scalar::Real(_))
        | (FieldType::Bool, Scalar::Bool(_)) => true,
        _ => false,
    }
}

impl Collection {
    /// Checks an order and its extent for `user`: 1 to [`MAX_ORDER_TERMS`] terms; each term names `id` or
    /// a field of the collection that is not `json` and not hidden from `user` in every row, and no field
    /// is in two terms; a `limit`
    /// from 1 to [`MAX_LIMIT`]; an `until` value of a kind that the first term's field can hold (null
    /// only where the field can read as null).
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn check_order(&self, order: &[OrderTerm], extent: &Extent, user: &User) -> Result<(), OrderError> {
        self.check_order_for(order, extent, &Authority::User(user.clone()))
    }

    /// `check_order` for an authority: with [`Authority::Full`] no field is refused as hidden.
    fn check_order_for(&self, order: &[OrderTerm], extent: &Extent, authority: &Authority) -> Result<(), OrderError> {
        let Some(first) = order.first() else {
            return Err(OrderError::NoTerms);
        };
        if order.len() > MAX_ORDER_TERMS {
            return Err(OrderError::TooManyTerms { limit: MAX_ORDER_TERMS });
        }
        for (index, term) in order.iter().enumerate() {
            let field = term.field.clone();
            if order[..index].iter().any(|earlier| earlier.field == term.field) {
                return Err(OrderError::DuplicateField { field });
            }
            match self.fields.get(&term.field) {
                None => return Err(OrderError::UnknownField { field }),
                Some(Field { field_type: FieldType::Json, .. }) => return Err(OrderError::NotOrderable { field }),
                Some(_) if self.hidden_for(&term.field, authority) => return Err(OrderError::HiddenField { field }),
                Some(_) => {}
            }
        }
        match extent {
            Extent::All => Ok(()),
            Extent::Limit(limit) if *limit == 0 || *limit > MAX_LIMIT => Err(OrderError::Limit { limit: *limit, max: MAX_LIMIT }),
            Extent::Limit(_) => Ok(()),
            Extent::Until(value) => match self.fields.get(&first.field) {
                Some(field) if until_fits(field, value) => Ok(()),
                _ => Err(OrderError::UntilKind { field: first.field.clone() }),
            },
        }
    }

    /// `check_order`, and the order in the form that the SQL of a query takes (`CheckedOrder`).
    pub(crate) fn checked_order<'a>(
        &self,
        order: &'a [OrderTerm],
        extent: &Extent,
        authority: &Authority,
    ) -> Result<CheckedOrder<'a>, OrderError> {
        self.check_order_for(order, extent, authority)?;
        Ok(CheckedOrder { terms: order })
    }

    /// Checks the values of the start of a page for a checked `order`: one value for each term, of a kind that the
    /// term's field can hold (null only where the field can read as null), as an `until` value is checked.
    pub(crate) fn check_after(&self, order: &[OrderTerm], values: &[Scalar]) -> Result<(), OrderError> {
        if values.len() != order.len() {
            return Err(OrderError::AfterCount { terms: order.len(), values: values.len() });
        }
        match order.iter().zip(values).find(|(term, value)| !self.fields.get(&term.field).is_some_and(|field| until_fits(field, value))) {
            Some((term, _)) => Err(OrderError::AfterKind { field: term.field.clone() }),
            None => Ok(()),
        }
    }
}
