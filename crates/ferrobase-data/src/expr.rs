//! One expression tree for access rules and subscription filters.
//! It compiles to SQL (for a query) and evaluates in memory (for a change event); both must agree.
//!
//! A condition is true, false or unknown, as in SQL: a comparison with a null operand is unknown, and `_not`
//! keeps unknown. `eval` gives true only for true, and the SQL of `to_sql` is 1, 0 or NULL. Each user of a
//! result reads it as "true" or "not true".
//!
//! An `Expr` is pure: it reads only the row and the user. A row rule that reads another collection
//! (`_exists`) is a `RowRule::WithExists` of the `rule` module, which has no in-memory evaluation.
//!
//! The JSON form (Hasura's spelling) is read and written by the `wire` module.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use crate::scalar::User;
use crate::{
    scalar::{Row, Scalar},
    schema::{Field, FieldType},
    wire::{self, Json},
};

/// A rule or a filter. Its JSON form is `{"owner": {"_eq": {"_user": "id"}}}`: `Deserialize` reads it
/// with `wire::read_condition`, and `Serialize` writes the canonical form with `wire::write_condition`.
///
/// A tree must pass `check` before `to_sql`; `eval` and `to_sql` give false for a tree that does not.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// The value of a field of the row.
    Field(String),
    /// A value of the calling user: `id` or `role` (both text). A filter cannot use it.
    User(String),
    /// A value of the session of the calling user (1c spec section 22a): `mfa` (a bool) or `kind` (a text). A filter
    /// cannot use it.
    Session(SessionField),
    /// A literal.
    Value(Scalar),
    /// Equal. Unknown when a side is null; values of two kinds are not equal.
    Eq(Box<Expr>, Box<Expr>),
    /// Not equal: the opposite of `Eq` when no side is null; unknown when a side is null.
    Ne(Box<Expr>, Box<Expr>),
    /// Less than. Unknown when a side is null; false when the kinds differ, as for each ordering.
    Lt(Box<Expr>, Box<Expr>),
    /// Less than or equal.
    Lte(Box<Expr>, Box<Expr>),
    /// Greater than.
    Gt(Box<Expr>, Box<Expr>),
    /// Greater than or equal.
    Gte(Box<Expr>, Box<Expr>),
    /// The field (the first part, which must be a `Field`) equals one of the literals by the rule of
    /// `Eq`. Unknown on a null field; an empty list is false on a field that is not null. At most
    /// `MAX_LITERALS` literals, and no null: `check` refuses a null
    /// literal. The JSON form is `{"state": {"_in": ["draft", "done"]}}`; `Not(In(..))` is
    /// `{"state": {"_nin": [..]}}`.
    In(Box<Expr>, Vec<Scalar>),
    /// The operand is null: true or false, never unknown. The operand is a `Field`, a `User` or a `Masked`.
    /// The JSON form is `{"f": {"_is_null": true}}`; `Not(IsNull(..))` is `{"f": {"_is_null": false}}`.
    IsNull(Box<Expr>),
    /// All conditions; true when empty.
    And(Vec<Expr>),
    /// Any condition; false when empty.
    Or(Vec<Expr>),
    /// The negation of a condition: true becomes false, false becomes true, and unknown stays unknown.
    Not(Box<Expr>),
    /// An operand: the value of `field` when `rule` is true for the row and the user, else null (also when
    /// `rule` is unknown). It is
    /// how a filter reads a field with a read rule, so that a hidden value reads as null (see
    /// `Collection::masked_filter`). Only the server builds it: it has no JSON form (a client filter and a
    /// compiled schema cannot hold it), and `check` refuses it.
    Masked {
        /// The field.
        field: String,
        /// The field's read rule: a pure condition that the schema checked.
        rule: Box<Expr>,
    },
}

/// The largest tree `check` accepts. Each comparison's SQL has a constant size, so the text is linear in this.
/// Each literal of an `In` is a node.
pub(crate) const MAX_NODES: usize = 256;

/// The most literals that an `In` can have.
pub const MAX_LITERALS: usize = 100;

/// The user values that a rule can read: `{"_user": "id"}` and `{"_user": "role"}`.
pub(crate) const USER_KEYS: [&str; 2] = ["id", "role"];

/// A value of the session that a rule can read (1c spec section 22a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionField {
    /// `{"_session": "mfa"}`: true when the session proved a second factor.
    Mfa,
    /// `{"_session": "kind"}`: `user`, `api_token`, `impersonation`, `package` or `server`.
    Kind,
    /// `{"_session": "package"}`: the package that started a package session; null for another kind.
    Package,
    /// `{"_session": "reason"}`: the reason of a package session; null for another kind.
    Reason,
}

impl SessionField {
    /// The key of the field in the JSON form.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SessionField::Mfa => "mfa",
            SessionField::Kind => "kind",
            SessionField::Package => "package",
            SessionField::Reason => "reason",
        }
    }

    /// The field of the key `key`; `None` for another key.
    #[must_use]
    pub fn parse(key: &str) -> Option<SessionField> {
        match key {
            "mfa" => Some(SessionField::Mfa),
            "kind" => Some(SessionField::Kind),
            "package" => Some(SessionField::Package),
            "reason" => Some(SessionField::Reason),
            _ => None,
        }
    }
}

/// The canonical JSON form; an error for a tree that has none (see `wire::write_condition`).
impl Serialize for Expr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        wire::write_condition(self).map_err(serde::ser::Error::custom)?.serialize(serializer)
    }
}

/// Reads the JSON form with `wire::read_condition`: a filter or a field rule (no `_exists`). Read it
/// from text (`serde_json::from_str`): a `serde_json::Value` has already lost a duplicate key.
impl<'de> Deserialize<'de> for Expr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Expr, D::Error> {
        wire::read_condition(&Json::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Why `Expr::check` refused a tree.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ExprError {
    /// A field that the collection does not have.
    #[error("unknown field \"{0}\"")]
    UnknownField(String),
    /// A user value (`_user`) in a filter: only rules may use one.
    #[error("a filter cannot use a user value")]
    UserNotAllowed,
    /// A session value (`_session`) in a filter: only rules may use one.
    #[error("a filter cannot use a session value")]
    SessionNotAllowed,
    /// An ordering operator (`_lt`, `_lte`, `_gt`, `_gte`) with a session value: a session value has `_eq`, `_neq`,
    /// `_in` and `_is_null` only (review 30, item 3; the client types agree).
    #[error("a session value cannot be compared with \"{operator}\"; it has \"_eq\", \"_neq\", \"_in\" and \"_is_null\" only")]
    SessionOrdering {
        /// The operator.
        operator: String,
    },
    /// A user value other than `id` and `role`.
    #[error("unknown user value \"{0}\"; a rule can use \"id\" and \"role\"")]
    UnknownUserValue(String),
    /// A comparison with a condition as an operand.
    #[error("a comparison can only compare a field, a user value or a literal")]
    NotAnOperand,
    /// A field, user value or literal where a condition must be.
    #[error("a filter or rule must be a comparison, or \"_and\", \"_or\" or \"_not\" of comparisons")]
    NotACondition,
    /// A `json` field as an operand: a rule or a filter cannot compare a JSON value.
    #[error("field \"{field}\" is a json field; a rule or a filter cannot compare it")]
    JsonOperand {
        /// The field.
        field: String,
    },
    /// An ordering operator (`_lt`, `_lte`, `_gt`, `_gte`) on a `bool`, `enum` or `relation` field: these
    /// fields have `_eq` and `_neq` only.
    #[error("field \"{field}\" cannot be compared with \"{operator}\"; a bool, enum or relation field has \"_eq\" and \"_neq\" only")]
    OperatorNotAllowed {
        /// The field.
        field: String,
        /// The operator.
        operator: String,
    },
    /// A literal `null` as an operand of a comparison.
    #[error("a null literal cannot be compared with \"{operator}\"; use \"_is_null\"")]
    NullLiteral {
        /// The operator.
        operator: String,
    },
    /// A literal `null` in the list of an `In`.
    #[error("a list cannot hold null: use \"_is_null\"")]
    NullInList,
    /// A real literal that is NaN, in a comparison or in the list of an `In`. JSON has no NaN; this is the guard
    /// for a tree built in code. SQLite binds a NaN as NULL, so `eval` and the SQL would not agree on it.
    #[error("a number literal cannot be NaN")]
    NanLiteral,
    /// An `IsNull` whose operand is a literal or a condition.
    #[error("\"_is_null\" needs a field or a user value")]
    IsNullNeedsAnOperand,
    /// More than 256 nodes.
    #[error("the expression has more than 256 nodes")]
    TooLarge,
    /// An `In` whose first part is not a field or a user value.
    #[error("\"_in\" needs a field or a user value")]
    InNeedsAnOperand,
    /// An `In` with more than `MAX_LITERALS` literals. The reader of the JSON form refuses such a list
    /// first; this is the guard for a tree built in code.
    #[error("\"_in\" has {0} literals; at most {MAX_LITERALS}")]
    TooManyLiterals(usize),
    /// A masked operand, which only the server builds.
    #[error("a filter or rule cannot hold a masked operand")]
    MaskedNotAllowed,
    /// A filter names a field that the user can read in no row: its read rule names no row field and is
    /// false for the user.
    #[error("field \"{field}\" is not readable for this user; a filter cannot name it")]
    HiddenField {
        /// The field.
        field: String,
    },
    /// The SQL of the query, with this filter and the read rules of the fields that it names, would bind
    /// more than `limit` values: SQLite could not run it.
    #[error("the filter is too large for this collection: its query would bind more than {limit} values; name fewer fields or literals")]
    FilterTooLarge {
        /// The most values that a query can bind.
        limit: usize,
    },
}

/// A value's kind for comparison. Values of different kinds are never equal and never ordered.
#[derive(PartialEq)]
enum Kind {
    Null,
    Number,
    Text,
}

fn kind(value: &Scalar) -> Kind {
    match value {
        Scalar::Null => Kind::Null,
        Scalar::Bool(_) | Scalar::Int(_) | Scalar::Real(_) => Kind::Number,
        Scalar::Text(_) => Kind::Text,
    }
}

/// True for a real literal that is NaN, which the shape check refuses (`ExprError::NanLiteral`).
pub(crate) fn is_nan(value: &Scalar) -> bool {
    matches!(value, Scalar::Real(real) if real.is_nan())
}

/// The double nearest to `int` (ties to even), as SQLite's `CAST(int AS REAL)` gives it.
#[expect(clippy::cast_precision_loss, reason = "the nearest double is the point: a real field compares in its own domain")]
pub(crate) fn nearest_double(int: i64) -> f64 {
    int as f64
}

/// Compares an integer with a real by their mathematical values, as SQLite does. `None` for NaN.
fn compare_int_real(i: i64, r: f64) -> Option<Ordering> {
    if r.is_nan() {
        return None;
    }
    // 2^63 is exactly representable; every real inside the range converts to i64 after `trunc` without loss.
    if r >= 9_223_372_036_854_775_808.0 {
        return Some(Ordering::Less);
    }
    if r < -9_223_372_036_854_775_808.0 {
        return Some(Ordering::Greater);
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the checks above keep r inside the i64 range and trunc leaves a whole number, so the cast is exact"
    )]
    let whole = r.trunc() as i64;
    match i.cmp(&whole) {
        Ordering::Equal => 0.0f64.partial_cmp(&r.fract()),
        other => Some(other),
    }
}

fn compare_numbers(a: &Scalar, b: &Scalar) -> Option<Ordering> {
    let integer = |v: &Scalar| match v {
        Scalar::Bool(x) => Some(i64::from(*x)),
        Scalar::Int(x) => Some(*x),
        _ => None,
    };
    match (integer(a), integer(b), a, b) {
        (Some(x), Some(y), _, _) => Some(x.cmp(&y)),
        (Some(x), None, _, Scalar::Real(y)) => compare_int_real(x, *y),
        (None, Some(y), Scalar::Real(x), _) => compare_int_real(y, *x).map(Ordering::reverse),
        (None, None, Scalar::Real(x), Scalar::Real(y)) => x.partial_cmp(y),
        _ => None,
    }
}

/// `None` when the two values are of different kinds or one is null. Text compares by UTF-8 bytes
/// (SQLite's `BINARY`); numbers by value. The one comparison of the filters and of the order.
pub(crate) fn compare(a: &Scalar, b: &Scalar) -> Option<Ordering> {
    match (kind(a), kind(b)) {
        (Kind::Number, Kind::Number) => compare_numbers(a, b),
        (Kind::Text, Kind::Text) => match (a, b) {
            (Scalar::Text(x), Scalar::Text(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
            _ => None,
        },
        _ => None,
    }
}

/// The value of `{"_user": key}`; `None` for a key that `check` refuses.
fn user_value(key: &str, user: &User) -> Option<Scalar> {
    match key {
        "id" => Some(Scalar::Text(user.id.to_string())),
        "role" => Some(Scalar::Text(user.role.clone())),
        _ => None,
    }
}

/// The value of `{"_session": field}`: `mfa` is a bool and `kind` a text, never null. `package` and `reason` are texts
/// of a package session and null for another kind, so an `eq` on them never lets another kind pass.
fn session_value(field: SessionField, user: &User) -> Scalar {
    let text_or_null = |value: Option<&str>| value.map_or(Scalar::Null, |text| Scalar::Text(text.to_string()));
    match field {
        SessionField::Mfa => Scalar::Bool(user.session.mfa),
        SessionField::Kind => Scalar::Text(user.session.kind.as_str().to_string()),
        SessionField::Package => text_or_null(user.session.package.as_deref()),
        SessionField::Reason => text_or_null(user.session.reason.as_deref()),
    }
}

/// The value of a condition: the three values of SQL. Only `True` lets a row match or a user pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Truth {
    True,
    False,
    Unknown,
}

/// The answer of [`Expr::fold_user`]: the value of a condition that reads no row field, or `Row` for one that reads the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Folded {
    /// The condition reads no row field: its value for the user, the same for each row.
    Known(Truth),
    /// The condition reads a field of the row.
    Row,
}

impl Truth {
    fn of(value: bool) -> Truth {
        if value { Truth::True } else { Truth::False }
    }

    pub(crate) fn not(self) -> Truth {
        match self {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            Truth::Unknown => Truth::Unknown,
        }
    }

    /// False when a part is false; else unknown when a part is unknown; else true. True for no part.
    fn all(parts: impl Iterator<Item = Truth>) -> Truth {
        let mut result = Truth::True;
        for part in parts {
            match part {
                Truth::False => return Truth::False,
                Truth::Unknown => result = Truth::Unknown,
                Truth::True => {}
            }
        }
        result
    }

    /// True when a part is true; else unknown when a part is unknown; else false. False for no part.
    fn any(parts: impl Iterator<Item = Truth>) -> Truth {
        Truth::all(parts.map(Truth::not)).not()
    }
}

/// SQL text and the values it binds, in the order the `?` marks appear.
pub(crate) struct Sql {
    /// The text, with a `?` for each value.
    pub(crate) text: String,
    /// The values, in the order of the `?` marks.
    pub(crate) params: Vec<Scalar>,
}

/// Where the SQL of a `Field` operand reads the field's value.
pub(crate) enum Columns<'a> {
    /// The column, by its quoted name only: the query has one table.
    Bare,
    /// The column of the table with this alias: `r."owner"`.
    Alias(&'a str),
    /// A bound value: the field's value in this map, null when the map lacks it. For a candidate row
    /// that is not in the table.
    Bound(&'a BTreeMap<String, Scalar>),
}

impl Columns<'_> {
    /// The SQL of the field `name`. The name must be a field of a validated schema: it goes into the text quoted.
    pub(crate) fn field(&self, name: &str) -> Sql {
        match self {
            Columns::Bare => Sql::new(format!("\"{name}\""), vec![]),
            Columns::Alias(alias) => Sql::new(format!("{alias}.\"{name}\""), vec![]),
            Columns::Bound(values) => Sql::new("?", vec![values.get(name).cloned().unwrap_or(Scalar::Null)]),
        }
    }
}

/// The SQL of `eq` for two operands: the same kind (a number or text), and equal with `BINARY` collation.
/// It is 1, 0 or NULL: NULL when a side is null (the kind of a null is NULL), and 0 for values of different kinds.
pub(crate) fn equal_sql(left: &Sql, right: &Sql) -> Sql {
    comparison_sql(left, right, "({} = {} AND {} = {})")
}

/// The equality of a pair of `_on` in an `_exists`: 1 or 0, never NULL. Two nulls are equal, and a null does not
/// equal a value; values that are not null compare as in `equal_sql`. A pair does not mean the same as `_eq`:
/// `_exists` is never unknown, so `_not` of it must not become true because a pair with a null stopped matching.
pub(crate) fn pair_equal_sql(left: &Sql, right: &Sql) -> Sql {
    comparison_sql(left, right, "({} IS {} AND {} IS {})")
}

/// A comparison of two operands by a template with four `{}` marks: the left kind, the right kind, the left
/// operand and the right operand; see `Expr::condition_sql`.
fn comparison_sql(left: &Sql, right: &Sql, template: &str) -> Sql {
    let (left_kind, right_kind) = (left.kind(), right.kind());
    // SQLite takes a comparison's collation from an explicit COLLATE first, else from a column
    // operand: without this, a column declared `COLLATE NOCASE` would compare case-blind here and
    // by bytes in `eval`. Both sides get it, so neither side's column collation can win.
    let (left, right) = (left.binary(), right.binary());
    join(template, &[&left_kind, &right_kind, &left, &right])
}

impl Sql {
    pub(crate) fn new(text: impl Into<String>, params: Vec<Scalar>) -> Self {
        Sql { text: text.into(), params }
    }

    /// The operand with SQLite's `BINARY` collation (byte order); a number ignores a collation.
    fn binary(&self) -> Sql {
        Sql::new(format!("{} COLLATE BINARY", self.text), self.params.clone())
    }

    /// SQL for a value's kind: 'n' for a number, NULL for a null, else SQLite's type name. A null kind makes the
    /// kind test of a comparison NULL. The operand text appears twice, so its values are bound twice.
    fn kind(&self) -> Sql {
        let operand = &self.text;
        let text = format!(
            "(CASE typeof({operand}) WHEN 'integer' THEN 'n' WHEN 'real' THEN 'n' WHEN 'null' THEN NULL ELSE typeof({operand}) END)"
        );
        Sql::new(text, [self.params.clone(), self.params.clone()].concat())
    }
}

/// Builds one SQL text from a template where `{}` marks each part, in order, and joins the values in the same order.
fn join(template: &str, parts: &[&Sql]) -> Sql {
    let mut text = String::new();
    let mut params = Vec::new();
    let mut pieces = template.split("{}");
    text.push_str(pieces.next().unwrap_or_default());
    for (part, piece) in parts.iter().zip(pieces) {
        text.push_str(&part.text);
        text.push_str(piece);
        params.extend(part.params.iter().cloned());
    }
    Sql::new(text, params)
}

impl Expr {
    pub(crate) fn node_count(&self) -> usize {
        match self {
            // The rule of a masked operand was checked with the schema: a filter that `check` accepted
            // keeps its size when it is masked.
            Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => 1,
            Expr::In(a, literals) => 1 + a.node_count() + literals.len(),
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                1 + a.node_count() + b.node_count()
            }
            Expr::And(items) | Expr::Or(items) => 1 + items.iter().map(Expr::node_count).sum::<usize>(),
            Expr::Not(inner) | Expr::IsNull(inner) => 1 + inner.node_count(),
        }
    }

    /// The names of the row fields that the tree reads: each `Field` operand and the field of each `In`.
    /// A tree that reads only the user and literals gives an empty set.
    #[must_use]
    pub fn row_fields(&self) -> BTreeSet<&str> {
        let mut names = BTreeSet::new();
        self.collect_row_fields(&mut names);
        names
    }

    fn collect_row_fields<'a>(&'a self, names: &mut BTreeSet<&'a str>) {
        match self {
            Expr::Field(name) => {
                names.insert(name);
            }
            Expr::User(_) | Expr::Session(_) | Expr::Value(_) => {}
            Expr::Masked { field, rule } => {
                names.insert(field);
                rule.collect_row_fields(names);
            }
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                a.collect_row_fields(names);
                b.collect_row_fields(names);
            }
            Expr::In(a, _) | Expr::Not(a) | Expr::IsNull(a) => a.collect_row_fields(names),
            Expr::And(items) | Expr::Or(items) => items.iter().for_each(|item| item.collect_row_fields(names)),
        }
    }

    fn is_operand(&self) -> bool {
        matches!(self, Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. })
    }

    /// The shape rule: an operand is a field, a known user value or a literal; a condition is a comparison
    /// of two operands, an `in` of a field or a user value and at most `MAX_LITERALS` literals, or
    /// and/or/not of conditions. `eval` and `to_sql` rely on it.
    pub(crate) fn check_shape(&self) -> Result<(), ExprError> {
        if self.node_count() > MAX_NODES {
            return Err(ExprError::TooLarge);
        }
        self.check_condition()
    }

    fn check_condition(&self) -> Result<(), ExprError> {
        match self {
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                if !(a.is_operand() && b.is_operand()) {
                    return Err(ExprError::NotAnOperand);
                }
                let ordering = match self {
                    Expr::Lt(..) => Some("_lt"),
                    Expr::Lte(..) => Some("_lte"),
                    Expr::Gt(..) => Some("_gt"),
                    Expr::Gte(..) => Some("_gte"),
                    _ => None,
                };
                if let Some(operator) = ordering
                    && (matches!(**a, Expr::Session(_)) || matches!(**b, Expr::Session(_)))
                {
                    return Err(ExprError::SessionOrdering { operator: operator.into() });
                }
                a.check_operand()?;
                b.check_operand()
            }
            // A user value in a list is for a rule (the core's manager roles); `check_names` refuses it in a filter.
            Expr::In(a, literals) => {
                if !matches!(**a, Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Masked { .. }) {
                    return Err(ExprError::InNeedsAnOperand);
                }
                a.check_operand()?;
                if literals.len() > MAX_LITERALS {
                    return Err(ExprError::TooManyLiterals(literals.len()));
                }
                if literals.iter().any(is_nan) {
                    return Err(ExprError::NanLiteral);
                }
                Ok(())
            }
            Expr::IsNull(a) => {
                if !matches!(**a, Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Masked { .. }) {
                    return Err(ExprError::IsNullNeedsAnOperand);
                }
                a.check_operand()
            }
            Expr::And(items) | Expr::Or(items) => items.iter().try_for_each(Expr::check_condition),
            Expr::Not(inner) => inner.check_condition(),
            Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => Err(ExprError::NotACondition),
        }
    }

    /// A user value must be one that `eval` and `to_sql` know; the rule of a masked operand must have the shape of a condition.
    fn check_operand(&self) -> Result<(), ExprError> {
        match self {
            Expr::User(key) if !USER_KEYS.contains(&key.as_str()) => Err(ExprError::UnknownUserValue(key.clone())),
            Expr::Value(value) if is_nan(value) => Err(ExprError::NanLiteral),
            Expr::Masked { rule, .. } => rule.check_condition(),
            _ => Ok(()),
        }
    }

    fn check_names(&self, fields: &BTreeMap<String, Field>, allow_user: bool) -> Result<(), ExprError> {
        match self {
            Expr::Field(name) => match fields.get(name) {
                None => Err(ExprError::UnknownField(name.clone())),
                Some(Field { field_type: FieldType::Json, .. }) => Err(ExprError::JsonOperand { field: name.clone() }),
                Some(_) => Ok(()),
            },
            Expr::Masked { .. } => Err(ExprError::MaskedNotAllowed),
            Expr::User(_) if !allow_user => Err(ExprError::UserNotAllowed),
            Expr::Session(_) if !allow_user => Err(ExprError::SessionNotAllowed),
            Expr::User(_) | Expr::Session(_) | Expr::Value(_) => Ok(()),
            // `in` follows `eq`: any field but a json one, and any literal but null.
            Expr::In(a, literals) => {
                a.check_names(fields, allow_user)?;
                if literals.iter().any(|literal| matches!(literal, Scalar::Null)) {
                    return Err(ExprError::NullInList);
                }
                Ok(())
            }
            // `_is_null` takes any field but a json one, as `eq` does.
            Expr::IsNull(a) => a.check_names(fields, allow_user),
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                a.check_names(fields, allow_user)?;
                b.check_names(fields, allow_user)?;
                let operator = self.operator();
                if [a, b].into_iter().any(|operand| matches!(**operand, Expr::Value(Scalar::Null))) {
                    return Err(ExprError::NullLiteral { operator: operator.into() });
                }
                if matches!(self, Expr::Eq(..) | Expr::Ne(..)) {
                    return Ok(());
                }
                for operand in [a, b] {
                    match &**operand {
                        Expr::Field(name)
                            if fields.get(name).is_some_and(|field| {
                                matches!(
                                    field.field_type,
                                    FieldType::Bool
                                        | FieldType::Enum(_)
                                        | FieldType::Relation { .. }
                                        | FieldType::File(_)
                                        | FieldType::Yjs(_)
                                )
                            }) =>
                        {
                            return Err(ExprError::OperatorNotAllowed { field: name.clone(), operator: operator.into() });
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            Expr::And(items) | Expr::Or(items) => items.iter().try_for_each(|item| item.check_names(fields, allow_user)),
            Expr::Not(inner) => inner.check_names(fields, allow_user),
        }
    }

    /// The name of a comparison's operator in the JSON form; empty for another node.
    fn operator(&self) -> &'static str {
        match self {
            Expr::Eq(..) => "_eq",
            Expr::Ne(..) => "_neq",
            Expr::Lt(..) => "_lt",
            Expr::Lte(..) => "_lte",
            Expr::Gt(..) => "_gt",
            Expr::Gte(..) => "_gte",
            Expr::In(..) => "_in",
            Expr::IsNull(..) => "_is_null",
            _ => "",
        }
    }

    /// Checks the tree against a collection's fields: its shape and size; each field exists and is not
    /// a `json` field; a user value only where it is permitted, and only `id` and `role`; no comparison
    /// and no list of `_in` holds a `null` literal (an is-null test is `IsNull`); an ordering (`_lt`,
    /// `_lte`, `_gt`, `_gte`) has no `bool`, `enum` or `relation` field as an operand; `_in` follows
    /// `_eq`; `IsNull` takes a field or a user value. A literal of another type than its field (a text
    /// field with a number) is allowed: the comparison is false.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn check(&self, fields: &BTreeMap<String, Field>, allow_user: bool) -> Result<(), ExprError> {
        self.check_shape()?;
        self.check_names(fields, allow_user)
    }

    /// `None` for a `json` value: each condition on one is unknown (decision D13). `check` refuses a json field
    /// in a rule or a filter, so this path is a defensive default that a checked tree never reaches.
    fn operand(&self, row: &Row, user: &User) -> Option<Scalar> {
        match self {
            Expr::Field(name) => row.get(name).map_or(Some(Scalar::Null), |value| Scalar::try_from(value).ok()),
            Expr::User(key) => user_value(key, user),
            Expr::Session(field) => Some(session_value(*field, user)),
            Expr::Value(value) => Some(value.clone()),
            // The field is shown only when its read rule is true: an unknown rule hides it.
            Expr::Masked { field, rule } => {
                if rule.eval_condition(row, user) == Truth::True {
                    Expr::Field(field.clone()).operand(row, user)
                } else {
                    Some(Scalar::Null)
                }
            }
            _ => Some(Scalar::Null),
        }
    }

    /// The value of this operand in a comparison with `other`, whose value is `other_value`. An integer literal
    /// compared with a field that holds a real is the nearest double of the integer: a field compares in the
    /// domain of its own values. A JavaScript client has one kind of number, and it writes a double at or above
    /// 2^53 with no fraction (`4611686018427390976` goes as `4611686018427391000`), which reads as an integer:
    /// its nearest double is the client's number again. Every other operand keeps its value, so an int field, a
    /// real literal and two literals compare exactly. `literal_sql` gives the same value in SQL.
    fn compared_value(&self, value: &Scalar, other: &Expr, other_value: &Scalar) -> Scalar {
        match (self, other, other_value) {
            (Expr::Value(Scalar::Int(int)), Expr::Field(_) | Expr::Masked { .. }, Scalar::Real(_)) => Scalar::Real(nearest_double(*int)),
            _ => value.clone(),
        }
    }

    /// The SQL of this operand in a comparison with `other`, whose SQL is `other_sql`: `operand` itself, but for an
    /// integer literal against a field, the literal's nearest double when the field's value is a real (see
    /// `compared_value`). Both values are bound; the text names only the other operand.
    fn literal_sql(&self, operand: Sql, other: &Expr, other_sql: &Sql) -> Sql {
        match (self, other) {
            (Expr::Value(Scalar::Int(int)), Expr::Field(_) | Expr::Masked { .. }) => Sql::new(
                format!("(CASE WHEN typeof({}) = 'real' THEN ? ELSE ? END)", other_sql.text),
                [other_sql.params.clone(), vec![Scalar::Real(nearest_double(*int)), Scalar::Int(*int)]].concat(),
            ),
            _ => operand,
        }
    }

    /// True only when the condition is true: unknown is "not true". A tree that `check` rejects for its
    /// shape or size is not true: it fails closed.
    #[must_use]
    pub fn eval(&self, row: &Row, user: &User) -> bool {
        self.check_shape().is_ok() && self.eval_condition(row, user) == Truth::True
    }

    /// The value of the condition for `user` when it reads no row field (three-valued: `Truth::Unknown` stays
    /// unknown), else `Folded::Row`. A condition that `check_shape` refuses is `Row`: its caller keeps it whole, so
    /// the rule fails closed as `to_sql` does.
    pub(crate) fn fold_user(&self, user: &User) -> Folded {
        if self.row_fields().is_empty() && self.check_shape().is_ok() {
            Folded::Known(self.eval_condition(&Row::new(), user))
        } else {
            Folded::Row
        }
    }

    fn eval_condition(&self, row: &Row, user: &User) -> Truth {
        // The two values of a comparison; `None` when one is null, or is a json value (which `check` refuses).
        let operands = |a: &Expr, b: &Expr| match (a.operand(row, user), b.operand(row, user)) {
            (Some(x), Some(y)) if !matches!(x, Scalar::Null) && !matches!(y, Scalar::Null) => {
                Some((a.compared_value(&x, b, &y), b.compared_value(&y, a, &x)))
            }
            _ => None,
        };
        let compared = |a: &Expr, b: &Expr, accept: fn(Option<Ordering>) -> bool| {
            operands(a, b).map_or(Truth::Unknown, |(x, y)| Truth::of(accept(compare(&x, &y))))
        };
        match self {
            Expr::Eq(a, b) => compared(a, b, |o| o == Some(Ordering::Equal)),
            Expr::Ne(a, b) => compared(a, b, |o| o != Some(Ordering::Equal)),
            Expr::Lt(a, b) => compared(a, b, |o| o == Some(Ordering::Less)),
            Expr::Lte(a, b) => compared(a, b, |o| matches!(o, Some(Ordering::Less | Ordering::Equal))),
            Expr::Gt(a, b) => compared(a, b, |o| o == Some(Ordering::Greater)),
            Expr::Gte(a, b) => compared(a, b, |o| matches!(o, Some(Ordering::Greater | Ordering::Equal))),
            Expr::In(a, literals) => match a.operand(row, user) {
                None | Some(Scalar::Null) => Truth::Unknown,
                Some(x) => Truth::any(literals.iter().map(|literal| match literal {
                    Scalar::Null => Truth::Unknown,
                    literal => {
                        let literal = Expr::Value(literal.clone()).compared_value(literal, a, &x);
                        Truth::of(compare(&x, &literal) == Some(Ordering::Equal))
                    }
                })),
            },
            Expr::IsNull(a) => a.operand(row, user).map_or(Truth::Unknown, |x| Truth::of(matches!(x, Scalar::Null))),
            Expr::And(items) => Truth::all(items.iter().map(|item| item.eval_condition(row, user))),
            Expr::Or(items) => Truth::any(items.iter().map(|item| item.eval_condition(row, user))),
            Expr::Not(inner) => inner.eval_condition(row, user).not(),
            Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => Truth::False,
        }
    }

    /// SQL text with `?` placeholders, and the values to bind, in order. The SQL is 1, 0 or NULL (unknown);
    /// only 1 is true. A tree that `check` rejects for its shape or size gives `(0)`: it fails closed. Call
    /// `check` first: a field name goes into the text as a quoted identifier.
    #[must_use]
    pub fn to_sql(&self, user: &User) -> (String, Vec<Scalar>) {
        if self.check_shape().is_err() {
            return ("(0)".to_string(), vec![]);
        }
        let sql = self.condition_sql(Some(user), &Columns::Bare);
        (sql.text, sql.params)
    }

    /// The SQL of an operand: a field reads from `columns`; a user value and a literal are bound. With no
    /// `user` (a filter of full authority, which `check` keeps free of user values), a user value is null:
    /// each comparison with it is unknown, so it fails closed.
    pub(crate) fn operand_sql(&self, user: Option<&User>, columns: &Columns<'_>) -> Sql {
        match self {
            Expr::Field(name) => columns.field(name),
            // `check_shape` refuses an unknown key, so the null is never used for one.
            Expr::User(key) => Sql::new("?", vec![user.and_then(|user| user_value(key, user)).unwrap_or(Scalar::Null)]),
            Expr::Session(field) => Sql::new("?", vec![user.map_or(Scalar::Null, |user| session_value(*field, user))]),
            Expr::Value(value) => Sql::new("?", vec![value.clone()]),
            // The column's value or NULL: its `typeof` is the column's type or 'null', so the kind guard of
            // a comparison treats it as it treats the column. The rule is 1, 0 or NULL, and `CASE WHEN NULL`
            // takes `ELSE`: an unknown rule hides the value.
            Expr::Masked { field, rule } => {
                let rule = rule.condition_sql(user, columns);
                let column = columns.field(field);
                Sql::new(format!("(CASE WHEN {} THEN {} ELSE NULL END)", rule.text, column.text), [rule.params, column.params].concat())
            }
            _ => Sql::new("NULL", vec![]),
        }
    }

    /// The SQL of the condition, 1, 0 or NULL (unknown), with each field read from `columns`. The tree must
    /// pass `check_shape`. A null operand has the kind NULL, so a comparison with it is NULL; `AND`, `OR` and
    /// `NOT` are SQLite's own three-valued operators.
    pub(crate) fn condition_sql(&self, user: Option<&User>, columns: &Columns<'_>) -> Sql {
        let operands = |a: &Expr, b: &Expr| {
            let (left, right) = (a.operand_sql(user, columns), b.operand_sql(user, columns));
            let left_value = a.literal_sql(Sql::new(left.text.clone(), left.params.clone()), b, &right);
            (left_value, b.literal_sql(right, a, &left))
        };
        let ordered = |a: &Expr, b: &Expr, op: &str| {
            let template = format!("({{}} = {{}} AND {{}} {op} {{}})");
            let (left, right) = operands(a, b);
            comparison_sql(&left, &right, &template)
        };
        let equal = |a: &Expr, b: &Expr| {
            let (left, right) = operands(a, b);
            equal_sql(&left, &right)
        };
        let list = |items: &[Expr], glue: &str| {
            let parts: Vec<Sql> = items.iter().map(|item| item.condition_sql(user, columns)).collect();
            let text = parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join(glue);
            Sql::new(format!("({text})"), parts.into_iter().flat_map(|part| part.params).collect())
        };
        match self {
            Expr::Eq(a, b) => equal(a, b),
            Expr::Ne(a, b) => {
                let inner = equal(a, b);
                Sql::new(format!("(NOT {})", inner.text), inner.params)
            }
            Expr::Lt(a, b) => ordered(a, b, "<"),
            Expr::Lte(a, b) => ordered(a, b, "<="),
            Expr::Gt(a, b) => ordered(a, b, ">"),
            Expr::Gte(a, b) => ordered(a, b, ">="),
            // In general not SQL's `IN`: the `eq` of each literal, joined by OR, has the kind guard of `eq`. An empty list is
            // unknown on a null field (decision D8), else false.
            Expr::In(a, literals) if literals.is_empty() => {
                let operand = a.operand_sql(user, columns);
                Sql::new(format!("(CASE WHEN {} IS NULL THEN NULL ELSE 0 END)", operand.text), operand.params)
            }
            // Only text literals: the kind guard of each `eq` is the one test that the operand is text, so the list is
            // one guard and SQL's `IN`, with the same result. SQLite searches a composite index with an `IN` and the
            // other equalities of the filter (`user = ? AND message IN (..)` on the index (message, user)); with an OR
            // of guarded equalities it cannot, and it searches an index of the other equalities alone, which can hold
            // many more rows.
            Expr::In(a, literals) if literals.iter().all(|literal| matches!(literal, Scalar::Text(_))) => {
                let operand = a.operand_sql(user, columns);
                let (kind, value) = (operand.kind(), operand.binary());
                let marks = vec!["?"; literals.len()].join(", ");
                Sql::new(
                    format!("({} = 'text' AND {} IN ({marks}))", kind.text, value.text),
                    [kind.params, value.params, literals.clone()].concat(),
                )
            }
            Expr::In(a, literals) => {
                let parts: Vec<Sql> = literals.iter().map(|literal| equal(a, &Expr::Value(literal.clone()))).collect();
                let text = parts.iter().map(|part| part.text.as_str()).collect::<Vec<_>>().join(" OR ");
                Sql::new(format!("({text})"), parts.into_iter().flat_map(|part| part.params).collect())
            }
            Expr::IsNull(a) => {
                let operand = a.operand_sql(user, columns);
                Sql::new(format!("({} IS NULL)", operand.text), operand.params)
            }
            Expr::And(items) if items.is_empty() => Sql::new("(1)", vec![]),
            Expr::Or(items) if items.is_empty() => Sql::new("(0)", vec![]),
            Expr::And(items) => list(items, " AND "),
            Expr::Or(items) => list(items, " OR "),
            Expr::Not(inner) => {
                let inner = inner.condition_sql(user, columns);
                Sql::new(format!("(NOT {})", inner.text), inner.params)
            }
            Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => Sql::new("(0)", vec![]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scalar::{Row, Scalar, Value};

    fn row(pairs: &[(&str, Scalar)]) -> Row {
        pairs.iter().map(|(k, v)| (k.to_string(), Value::from(v.clone()))).collect()
    }

    fn user() -> User {
        crate::scalar::test_user(crate::test_id("alice"), "member")
    }

    #[test]
    fn json_form_round_trips() {
        let json = r#"{"_or":[{"private":{"_eq":false}},{"owner":{"_eq":{"_user":"id"}}}]}"#;
        let expr: Expr = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&expr).unwrap(), json);
    }

    /// What SQLite gives for the SQL of `expr` on the one row `(f, g)`: 1, 0 or NULL.
    fn sql_on_row(expr: &Expr, f: &Scalar, g: &Scalar) -> Option<i64> {
        let db = crate::connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE x (f TEXT, g INTEGER)").unwrap();
        db.execute("INSERT INTO x VALUES (?, ?)", rusqlite::params![f, g]).unwrap();
        let (sql, params) = expr.to_sql(&user());
        db.query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |r| r.get(0)).unwrap()
    }

    /// Each form of the table of spec section 2 is not true on a row where `f` is null, in `eval` and in SQL.
    #[test]
    fn the_forms_of_section_2_are_not_true_where_the_field_is_null() {
        let f = || Box::new(Expr::Field("f".into()));
        let g = || Box::new(Expr::Field("g".into()));
        let x = || Box::new(Expr::Value(Scalar::Text("x".into())));
        let not = |expr: Expr| Expr::Not(Box::new(expr));
        let one = Scalar::Int(1);
        let forms = [
            (not(Expr::Eq(f(), x())), one.clone()),
            (not(Expr::In(f(), vec![Scalar::Text("x".into()), Scalar::Text("y".into())])), one.clone()),
            (Expr::Eq(f(), g()), Scalar::Null),
            (not(Expr::Gt(f(), Box::new(Expr::Value(Scalar::Int(1))))), one.clone()),
            (not(Expr::And(vec![Expr::Eq(f(), x()), Expr::Eq(g(), Box::new(Expr::Value(Scalar::Int(1))))])), one.clone()),
            (not(Expr::Or(vec![Expr::Eq(f(), x()), Expr::Eq(g(), Box::new(Expr::Value(Scalar::Int(2))))])), one.clone()),
        ];
        assert!(!forms.is_empty());
        for (form, g_value) in forms {
            let null_row = row(&[("f", Scalar::Null), ("g", g_value.clone())]);
            assert!(!form.eval(&null_row, &user()), "{form:?}");
            assert!(!Expr::Not(Box::new(form.clone())).eval(&null_row, &user()), "unknown: {form:?}");
            assert_eq!(sql_on_row(&form, &Scalar::Null, &g_value), None, "{form:?}");
        }
    }

    #[test]
    fn a_comparison_with_a_null_operand_is_unknown_and_an_ordering_of_values_is_two_valued() {
        let lt = Expr::Lt(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Int(5))));
        let null_row = row(&[("a", Scalar::Null)]);
        assert!(!lt.eval(&null_row, &user()) && !Expr::Not(Box::new(lt.clone())).eval(&null_row, &user()));
        assert!(lt.eval(&row(&[("a", Scalar::Int(4))]), &user()));
        assert!(Expr::Not(Box::new(lt)).eval(&row(&[("a", Scalar::Int(6))]), &user()));
        // An unchecked tree with a null literal (decision D7): the comparison is unknown, not the whole tree.
        let null_literal = Expr::Eq(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Null)));
        assert!(!null_literal.eval(&null_row, &user()) && !Expr::Not(Box::new(null_literal.clone())).eval(&null_row, &user()));
        let either = Expr::Or(vec![null_literal, eq(Expr::Field("b".into()), Expr::Value(Scalar::Int(1)))]);
        assert!(either.eval(&row(&[("a", Scalar::Null), ("b", Scalar::Int(1))]), &user()));
    }

    #[test]
    fn pair_equal_sql_is_null_safe_and_never_null() {
        let db = crate::connection::open_in_memory().unwrap();
        let bound = |value: Scalar| Sql::new("?", vec![value]);
        let text = |value: &str| Scalar::Text(value.into());
        let pairs = [
            (Scalar::Null, Scalar::Null, 1),
            (Scalar::Null, Scalar::Int(1), 0),
            (text("a"), Scalar::Null, 0),
            (Scalar::Int(1), Scalar::Real(1.0), 1),
            (text("a"), text("a"), 1),
            (text("a"), Scalar::Int(1), 0),
            (Scalar::Bool(true), Scalar::Int(1), 1),
        ];
        assert!(!pairs.is_empty());
        for (left, right, expected) in pairs {
            let sql = pair_equal_sql(&bound(left.clone()), &bound(right.clone()));
            let answer: i64 = db
                .query_row(&format!("SELECT {}", sql.text), rusqlite::params_from_iter(sql.params.iter()), |r| r.get(0))
                .unwrap_or_else(|error| panic!("{left:?} {right:?}: {error}"));
            assert_eq!(answer, expected, "{left:?} {right:?}");
        }
    }

    #[test]
    fn text_and_number_are_never_equal() {
        let eq = Expr::Eq(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Int(1))));
        assert!(!eq.eval(&row(&[("a", Scalar::Text("1".into()))]), &user()));
    }

    #[test]
    fn int_and_real_compare_as_numbers_and_bool_is_zero_or_one() {
        let eq = Expr::Eq(Box::new(Expr::Value(Scalar::Int(1))), Box::new(Expr::Value(Scalar::Real(1.0))));
        assert!(eq.eval(&Row::new(), &user()));
        let flag = Expr::Eq(Box::new(Expr::Field("b".into())), Box::new(Expr::Value(Scalar::Bool(true))));
        assert!(flag.eval(&row(&[("b", Scalar::Int(1))]), &user()));
    }

    /// Decision D13: a json value makes each condition unknown, so it fails closed under each number of `_not`.
    #[test]
    fn a_condition_on_a_json_value_is_not_true_under_each_number_of_not() {
        let data: Row = [("data".to_string(), Value::Json(serde_json::json!({"a": 1})))].into();
        let field = || Box::new(Expr::Field("data".into()));
        let conditions = [
            Expr::Eq(field(), Box::new(Expr::Value(Scalar::Int(1)))),
            Expr::Lt(field(), Box::new(Expr::Value(Scalar::Int(1)))),
            Expr::IsNull(field()),
            Expr::In(field(), vec![Scalar::Int(1)]),
            Expr::In(field(), vec![]),
        ];
        assert!(!conditions.is_empty());
        for condition in conditions {
            let mut wrapped = condition;
            for depth in 0..3 {
                assert!(!wrapped.eval(&data, &user()), "{depth}: {wrapped:?}");
                wrapped = Expr::Not(Box::new(wrapped));
            }
        }
    }

    /// SQLite binds a NaN as NULL, and `compare` gives no order for it: `eval` and the SQL would not agree.
    /// The shape check refuses a NaN literal, so `check` refuses it, and `eval` and `to_sql` both fail closed.
    #[test]
    fn a_nan_literal_is_refused_and_fails_closed_in_eval_and_in_sql() {
        let nan = || Box::new(Expr::Value(Scalar::Real(f64::NAN)));
        let field = || Box::new(Expr::Field("r".into()));
        let trees = [
            Expr::Ne(field(), nan()),
            Expr::Eq(nan(), field()),
            Expr::Lt(field(), nan()),
            Expr::In(field(), vec![Scalar::Int(1), Scalar::Real(f64::NAN)]),
        ];
        assert!(!trees.is_empty());
        let row = row(&[("r", Scalar::Real(1.0))]);
        for tree in trees {
            assert_eq!(tree.check(&typed_fields(), true), Err(ExprError::NanLiteral), "{tree:?}");
            for wrapped in [tree.clone(), Expr::Not(Box::new(tree.clone()))] {
                assert!(!wrapped.eval(&row, &user()), "{wrapped:?}");
                assert_eq!(wrapped.to_sql(&user()), ("(0)".to_string(), vec![]), "{wrapped:?}");
            }
        }
    }

    #[test]
    fn empty_and_is_true_and_empty_or_is_false() {
        assert!(Expr::And(vec![]).eval(&Row::new(), &user()));
        assert!(!Expr::Or(vec![]).eval(&Row::new(), &user()));
    }

    #[test]
    fn user_value_resolves() {
        let mine = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
        assert!(mine.eval(&row(&[("owner", Scalar::Text(crate::test_id("alice")))]), &user()));
        assert!(!mine.eval(&row(&[("owner", Scalar::Text(crate::test_id("bob")))]), &user()));
    }

    #[test]
    fn check_rejects_an_unknown_field_and_a_user_node_in_a_filter() {
        let fields = text_fields(&["title"]);
        let is_null = |operand: Expr| Expr::IsNull(Box::new(operand));
        assert_eq!(is_null(Expr::Field("nope".into())).check(&fields, true), Err(ExprError::UnknownField("nope".into())));
        assert_eq!(is_null(Expr::User("id".into())).check(&fields, false), Err(ExprError::UserNotAllowed));
        assert_eq!(is_null(Expr::User("email".into())).check(&fields, true), Err(ExprError::UnknownUserValue("email".into())));
    }

    #[test]
    fn to_sql_binds_every_value() {
        let expr = Expr::Eq(Box::new(Expr::Field("title".into())), Box::new(Expr::Value(Scalar::Text("x'; DROP TABLE notes;--".into()))));
        let (sql, params) = expr.to_sql(&user());
        assert!(!sql.contains("DROP"), "{sql}");
        assert!(params.contains(&Scalar::Text("x'; DROP TABLE notes;--".into())));
    }

    fn eq(a: Expr, b: Expr) -> Expr {
        Expr::Eq(Box::new(a), Box::new(b))
    }

    fn text_fields(names: &[&str]) -> BTreeMap<String, Field> {
        names
            .iter()
            .map(|name| {
                (
                    name.to_string(),
                    Field {
                        field_type: FieldType::Text,
                        required: false,
                        default: None,
                        read: None,
                        write: None,
                        derived: false,
                        max_bytes: None,
                    },
                )
            })
            .collect()
    }

    fn fields() -> BTreeMap<String, Field> {
        text_fields(&["a"])
    }

    #[test]
    fn check_refuses_a_json_field_as_an_operand() {
        let mut fields = fields();
        fields.insert(
            "data".into(),
            Field { field_type: FieldType::Json, required: false, default: None, read: None, write: None, derived: false, max_bytes: None },
        );
        let not_eq = Expr::Not(Box::new(eq(Expr::Field("data".into()), Expr::Value(Scalar::Int(1)))));
        assert_eq!(not_eq.check(&fields, false), Err(ExprError::JsonOperand { field: "data".into() }));
        assert_eq!(eq(Expr::Field("a".into()), Expr::Value(Scalar::Int(1))).check(&fields, false), Ok(()));
    }

    #[test]
    fn check_rejects_a_condition_as_an_operand_and_an_operand_as_a_condition() {
        let nested = eq(eq(Expr::Field("a".into()), Expr::Value(Scalar::Int(1))), Expr::Value(Scalar::Bool(true)));
        assert_eq!(nested.check(&fields(), true), Err(ExprError::NotAnOperand));
        assert_eq!(Expr::Field("a".into()).check(&fields(), true), Err(ExprError::NotACondition));
        assert_eq!(Expr::Not(Box::new(Expr::Value(Scalar::Bool(true)))).check(&fields(), true), Err(ExprError::NotACondition));
        assert_eq!(Expr::And(vec![Expr::User("id".into())]).check(&fields(), true), Err(ExprError::NotACondition));
    }

    fn chain(comparisons: usize) -> Expr {
        let one = || eq(Expr::Field("a".into()), Expr::Value(Scalar::Int(1)));
        Expr::And((0..comparisons).map(|_| one()).collect())
    }

    #[test]
    fn check_rejects_more_than_256_nodes() {
        // And is 1 node, each comparison is 3
        assert_eq!(chain(85).check(&fields(), true), Ok(()));
        assert_eq!(chain(86).check(&fields(), true), Err(ExprError::TooLarge));
    }

    #[test]
    fn sql_of_a_tree_at_the_limit_is_small() {
        let one = || Expr::Lt(Box::new(Expr::Value(Scalar::Int(1))), Box::new(Expr::Value(Scalar::Int(2))));
        let widest = Expr::And((0..85).map(|_| one()).collect());
        assert_eq!(widest.check(&fields(), true), Ok(()));
        let (sql, params) = widest.to_sql(&user());
        assert!(sql.len() < 64 * 1024, "{}", sql.len());
        assert!(params.len() < 1000, "{}", params.len());
        // a tree of Not nodes is the deepest at the limit
        let mut deep = eq(Expr::Field("a".into()), Expr::Value(Scalar::Int(1)));
        for _ in 0..253 {
            deep = Expr::Not(Box::new(deep));
        }
        assert_eq!(deep.check(&fields(), true), Ok(()));
        assert!(deep.to_sql(&user()).0.len() < 64 * 1024);
    }

    #[test]
    fn eval_and_to_sql_fail_closed_on_a_tree_that_check_rejects() {
        let nested = Expr::Not(Box::new(eq(eq(Expr::Field("a".into()), Expr::Value(Scalar::Int(1))), Expr::Value(Scalar::Bool(true)))));
        let bare = Expr::Not(Box::new(Expr::Field("a".into())));
        for bad in [nested, bare, chain(86), Expr::Value(Scalar::Bool(true))] {
            assert!(!bad.eval(&row(&[("a", Scalar::Int(1))]), &user()));
            assert_eq!(bad.to_sql(&user()), ("(0)".to_string(), vec![]));
        }
    }

    fn typed_fields() -> BTreeMap<String, Field> {
        let field = |field_type: FieldType| Field {
            field_type,
            required: false,
            default: None,
            read: None,
            write: None,
            derived: false,
            max_bytes: None,
        };
        let target = crate::names::CollectionName::parse("demo/people").unwrap();
        [
            ("t", field(FieldType::Text)),
            ("n", field(FieldType::Int)),
            ("r", field(FieldType::Real)),
            ("d", field(FieldType::Date)),
            ("b", field(FieldType::Bool)),
            ("e", field(FieldType::Enum(vec!["a".into(), "b".into()]))),
            ("p", field(FieldType::Relation { target, on_delete: crate::schema::OnDelete::Restrict })),
            ("j", field(FieldType::Json)),
        ]
        .into_iter()
        .map(|(name, field)| (name.to_string(), field))
        .collect()
    }

    type Op = fn(Box<Expr>, Box<Expr>) -> Expr;

    const ORDERING: [(Op, &str); 4] = [(Expr::Lt, "_lt"), (Expr::Lte, "_lte"), (Expr::Gt, "_gt"), (Expr::Gte, "_gte")];
    const EQUALITY: [Op; 2] = [Expr::Eq, Expr::Ne];

    fn compare(op: Op, a: Expr, b: Expr) -> Expr {
        op(Box::new(a), Box::new(b))
    }

    fn field(name: &str) -> Expr {
        Expr::Field(name.into())
    }

    #[test]
    fn check_allows_every_comparison_on_text_int_real_and_date() {
        for name in ["t", "n", "r", "d", "id"] {
            let mut fields = typed_fields();
            fields.insert(
                "id".into(),
                Field {
                    field_type: FieldType::Text,
                    required: true,
                    default: None,
                    read: None,
                    write: None,
                    derived: false,
                    max_bytes: None,
                },
            );
            for (op, _) in ORDERING {
                assert_eq!(compare(op, field(name), Expr::Value(Scalar::Int(1))).check(&fields, true), Ok(()), "{name}");
                assert_eq!(compare(op, Expr::User("id".into()), field(name)).check(&fields, true), Ok(()), "{name}");
            }
            for op in EQUALITY {
                assert_eq!(compare(op, field(name), Expr::Value(Scalar::Int(1))).check(&fields, true), Ok(()), "{name}");
            }
        }
    }

    #[test]
    fn check_allows_only_eq_and_ne_on_bool_enum_and_relation() {
        for name in ["b", "e", "p"] {
            for op in EQUALITY {
                assert_eq!(compare(op, field(name), Expr::Value(Scalar::Text("a".into()))).check(&typed_fields(), true), Ok(()));
                assert_eq!(compare(op, field(name), field("t")).check(&typed_fields(), true), Ok(()));
            }
            for (op, operator) in ORDERING {
                let refused = Err(ExprError::OperatorNotAllowed { field: name.into(), operator: operator.into() });
                assert_eq!(compare(op, field(name), Expr::Value(Scalar::Int(1))).check(&typed_fields(), true), refused, "{name}");
                // a two-field comparison follows the stricter field, on either side
                assert_eq!(compare(op, field("t"), field(name)).check(&typed_fields(), true), refused, "{name}");
                let nested = Expr::Not(Box::new(Expr::And(vec![compare(op, field(name), Expr::User("id".into()))])));
                assert_eq!(nested.check(&typed_fields(), true), refused, "{name}");
            }
        }
    }

    #[test]
    fn check_refuses_a_json_field_with_every_operator() {
        for op in EQUALITY.into_iter().chain(ORDERING.map(|(op, _)| op)) {
            let refused = Err(ExprError::JsonOperand { field: "j".into() });
            assert_eq!(compare(op, field("j"), Expr::Value(Scalar::Null)).check(&typed_fields(), true), refused);
            assert_eq!(compare(op, field("t"), field("j")).check(&typed_fields(), true), refused);
        }
    }

    #[test]
    fn check_refuses_a_null_literal_in_each_position() {
        for (op, operator) in [(Expr::Eq as Op, "_eq"), (Expr::Ne, "_neq")].into_iter().chain(ORDERING) {
            for (a, b) in [(field("n"), Expr::Value(Scalar::Null)), (Expr::Value(Scalar::Null), field("t"))] {
                assert_eq!(compare(op, a, b).check(&typed_fields(), true), Err(ExprError::NullLiteral { operator: operator.into() }));
            }
        }
        assert_eq!(is_in("t", vec![Scalar::Int(1), Scalar::Null]).check(&typed_fields(), true), Err(ExprError::NullInList));
        let nested = Expr::Not(Box::new(Expr::And(vec![compare(Expr::Eq, field("t"), Expr::Value(Scalar::Null))])));
        assert_eq!(nested.check(&typed_fields(), true), Err(ExprError::NullLiteral { operator: "_eq".into() }));
    }

    #[test]
    fn is_null_takes_a_field_or_a_user_value_and_is_refused_on_a_json_field() {
        let is_null = |operand: Expr| Expr::IsNull(Box::new(operand));
        for name in ["t", "n", "r", "d", "b", "e", "p"] {
            assert_eq!(is_null(field(name)).check(&typed_fields(), false), Ok(()), "{name}");
        }
        assert_eq!(is_null(Expr::User("id".into())).check(&typed_fields(), true), Ok(()));
        assert_eq!(is_null(Expr::User("id".into())).check(&typed_fields(), false), Err(ExprError::UserNotAllowed));
        assert_eq!(is_null(field("j")).check(&typed_fields(), true), Err(ExprError::JsonOperand { field: "j".into() }));
        assert_eq!(is_null(Expr::Value(Scalar::Int(1))).check(&typed_fields(), true), Err(ExprError::IsNullNeedsAnOperand));
        assert_eq!(is_null(eq(field("t"), field("t"))).check(&typed_fields(), true), Err(ExprError::IsNullNeedsAnOperand));
        let null_row = row(&[("t", Scalar::Null)]);
        let text_row = row(&[("t", Scalar::Text("x".into()))]);
        assert!(is_null(field("t")).eval(&null_row, &user()) && !is_null(field("t")).eval(&text_row, &user()));
        assert!(is_null(field("t")).eval(&Row::new(), &user()), "a missing field is null");
        assert!(!is_null(Expr::User("id".into())).eval(&Row::new(), &user()));
        assert_eq!(is_null(field("t")).to_sql(&user()), ("(\"t\" IS NULL)".to_string(), vec![]));
        assert_eq!(is_null(field("t")).node_count(), 2);
        assert_eq!(is_null(field("t")).row_fields().into_iter().collect::<Vec<_>>(), ["t"]);
    }

    #[test]
    fn check_allows_a_literal_of_another_type_and_it_evaluates_false() {
        // A text field compared with a number is not refused at check time: the typeof guards make it false.
        let text_with_number = compare(Expr::Eq, field("t"), Expr::Value(Scalar::Int(1)));
        assert_eq!(text_with_number.check(&typed_fields(), true), Ok(()));
        assert!(!text_with_number.eval(&row(&[("t", Scalar::Text("1".into()))]), &user()));
        let number_with_text = compare(Expr::Lt, field("n"), Expr::Value(Scalar::Text("9".into())));
        assert_eq!(number_with_text.check(&typed_fields(), true), Ok(()));
        assert!(!number_with_text.eval(&row(&[("n", Scalar::Int(1))]), &user()));
    }

    #[test]
    fn null_is_three_valued() {
        let null_row = row(&[("n", Scalar::Null)]);
        let one_row = row(&[("n", Scalar::Int(1))]);
        let is_null = Expr::IsNull(Box::new(field("n")));
        assert!(is_null.eval(&null_row, &user()) && !is_null.eval(&one_row, &user()));
        assert!(Expr::Not(Box::new(is_null)).eval(&one_row, &user()), "_is_null is never unknown");
        let not = |expr: Expr| Expr::Not(Box::new(expr));
        for op in EQUALITY.into_iter().chain(ORDERING.map(|(op, _)| op)) {
            let compared = compare(op, field("n"), Expr::Value(Scalar::Int(1)));
            assert!(!compared.eval(&null_row, &user()));
            assert!(!not(compared.clone()).eval(&null_row, &user()), "not of an unknown comparison is unknown");
            assert!(!not(not(compared)).eval(&null_row, &user()));
        }
        assert!(compare(Expr::Ne, field("n"), Expr::Value(Scalar::Int(2))).eval(&one_row, &user()));
    }

    #[test]
    fn integers_compare_exactly_above_2_pow_53() {
        let big = |x: i64| Expr::Value(Scalar::Int(x));
        assert!(!eq(big(9007199254740993), big(9007199254740992)).eval(&Row::new(), &user()));
        let real = Expr::Value(Scalar::Real(9007199254740992.0));
        assert!(Expr::Gt(Box::new(big(9007199254740993)), Box::new(real)).eval(&Row::new(), &user()));
    }

    /// The truth of `expr` in `eval` and in SQLite, on a row whose real field `r` and int field `n` hold the values.
    fn real_and_int(expr: &Expr, r: f64, n: i64) -> (bool, Option<i64>) {
        let row = row(&[("r", Scalar::Real(r)), ("n", Scalar::Int(n))]);
        let db = crate::connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE x (r REAL, n INTEGER) STRICT").unwrap();
        db.execute("INSERT INTO x VALUES (?, ?)", rusqlite::params![r, n]).unwrap();
        let (sql, params) = expr.to_sql(&user());
        let answer = db.query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |r| r.get(0)).unwrap();
        (expr.eval(&row, &user()), answer)
    }

    /// A JavaScript client writes the number 4611686018427390976 (a double) as `4611686018427391000`, which reads as an
    /// integer. Against a real field, an integer literal compares as its nearest double: the client's number.
    #[test]
    fn an_integer_literal_compares_with_a_real_field_as_its_nearest_double() {
        let stored = 4_611_686_018_427_390_976.0;
        let written = || Box::new(Expr::Value(Scalar::Int(4_611_686_018_427_391_000)));
        let r = || Box::new(field("r"));
        let cases = [
            (Expr::Eq(r(), written()), true),
            (Expr::Eq(written(), r()), true),
            (Expr::Ne(r(), written()), false),
            (Expr::Lt(r(), written()), false),
            (Expr::Gt(written(), r()), false),
            (Expr::Lte(r(), written()), true),
            (Expr::Gte(written(), r()), true),
            (is_in("r", vec![Scalar::Int(4_611_686_018_427_391_000)]), true),
            // 2^53 + 1 is not a double: its nearest is 2^53 (ties to even).
            (Expr::Eq(r(), Box::new(Expr::Value(Scalar::Int(9_007_199_254_740_993)))), false),
        ];
        for (expr, expected) in cases {
            assert_eq!(real_and_int(&expr, stored, 0), (expected, Some(i64::from(expected))), "{expr:?}");
        }
        let at_2_pow_53 = Expr::Eq(r(), Box::new(Expr::Value(Scalar::Int(9_007_199_254_740_993))));
        assert_eq!(real_and_int(&at_2_pow_53, 9_007_199_254_740_992.0, 0), (true, Some(1)));
        // An int field compares exactly: 2^53 + 1 is not 2^53.
        let n = || Box::new(field("n"));
        let exact = [
            (Expr::Eq(n(), Box::new(Expr::Value(Scalar::Int(9_007_199_254_740_993)))), false),
            (Expr::Lt(n(), Box::new(Expr::Value(Scalar::Int(9_007_199_254_740_993)))), true),
            (is_in("n", vec![Scalar::Int(9_007_199_254_740_993)]), false),
        ];
        for (expr, expected) in exact {
            assert_eq!(real_and_int(&expr, 0.0, 9_007_199_254_740_992), (expected, Some(i64::from(expected))), "{expr:?}");
        }
        // A real literal against an int field, and two literals, stay exact.
        let real_literal = Expr::Gt(Box::new(Expr::Value(Scalar::Real(9_007_199_254_740_992.0))), n());
        assert_eq!(real_and_int(&real_literal, 0.0, 9_007_199_254_740_991), (true, Some(1)));
    }

    fn is_in(field_name: &str, literals: Vec<Scalar>) -> Expr {
        Expr::In(Box::new(field(field_name)), literals)
    }

    #[test]
    fn in_json_form_round_trips() {
        let json = r#"{"state":{"_in":["draft",2,1]}}"#;
        let expr: Expr = serde_json::from_str(json).unwrap();
        assert_eq!(expr, is_in("state", vec![Scalar::Text("draft".into()), Scalar::Int(2), Scalar::Int(1)]));
        assert_eq!(serde_json::to_string(&expr).unwrap(), json);
        assert_eq!(serde_json::from_str::<Expr>(r#"{"n":{"_in":[]}}"#).unwrap(), is_in("n", vec![]));
        assert!(serde_json::from_str::<Expr>(r#"{"n":{"_in":[{"_field":"m"}]}}"#).is_err(), "a list item is a literal");
    }

    #[test]
    fn serialize_refuses_a_tree_with_no_json_form() {
        let two_literals = eq(Expr::Value(Scalar::Int(1)), Expr::Value(Scalar::Int(1)));
        let error = serde_json::to_string(&two_literals).unwrap_err().to_string();
        assert!(error.contains("a comparison of two literals has no JSON form"), "{error}");
        let error = serde_json::from_str::<Expr>(r#"{"a":{"_eq":1},"a":{"_eq":2}}"#).unwrap_err().to_string();
        assert!(error.contains(r#"the key "a" appears twice"#), "{error}");
    }

    #[test]
    fn in_is_true_when_the_field_equals_a_literal_by_the_rule_of_eq() {
        let text = |value: &str| Scalar::Text(value.into());
        let state = |value: Scalar| row(&[("t", value)]);
        let list = is_in("t", vec![text("draft"), text("done")]);
        assert!(list.eval(&state(text("draft")), &user()));
        assert!(!list.eval(&state(text("DRAFT")), &user()), "text is compared by bytes");
        assert!(!list.eval(&state(Scalar::Null), &user()), "in on a null field is unknown");
        assert!(!is_in("t", vec![Scalar::Int(1)]).eval(&state(text("1")), &user()), "different kinds are never equal");
        assert!(is_in("n", vec![Scalar::Real(2.0)]).eval(&row(&[("n", Scalar::Int(2))]), &user()), "int and real compare as numbers");
        assert!(is_in("b", vec![Scalar::Int(1)]).eval(&row(&[("b", Scalar::Bool(true))]), &user()));
        assert!(!is_in("t", vec![]).eval(&state(text("x")), &user()), "an empty list is false");
        assert!(Expr::Not(Box::new(is_in("t", vec![]))).eval(&state(text("x")), &user()), "not of false is true");
        assert!(!is_in("t", vec![]).eval(&state(Scalar::Null), &user()));
        assert!(!Expr::Not(Box::new(is_in("t", vec![]))).eval(&state(Scalar::Null), &user()), "an empty list on null is unknown (D8)");
        assert!(!Expr::Not(Box::new(list.clone())).eval(&state(Scalar::Null), &user()), "not of unknown is unknown");
        assert!(Expr::Not(Box::new(list)).eval(&state(text("y")), &user()));
    }

    /// `eval` and the SQL agree on a list of a user value: the role of `user()` is `member`.
    #[test]
    fn in_of_a_user_value_is_the_same_in_eval_and_in_sql() {
        let role_in =
            |roles: &[&str]| Expr::In(Box::new(Expr::User("role".into())), roles.iter().map(|role| Scalar::Text((*role).into())).collect());
        for (expr, expected) in [(role_in(&["owner", "member"]), true), (role_in(&["owner"]), false), (role_in(&[]), false)] {
            assert_eq!(expr.check_shape(), Ok(()), "{expr:?}");
            assert_eq!(expr.eval(&row(&[]), &user()), expected, "{expr:?}");
            assert_eq!(sql_on_row(&expr, &Scalar::Null, &Scalar::Null), Some(i64::from(expected)), "{expr:?}");
        }
    }

    #[test]
    fn check_allows_in_on_every_kind_but_json_and_refuses_another_first_operand_and_a_long_list() {
        for name in ["t", "n", "r", "d", "b", "e", "p"] {
            assert_eq!(is_in(name, vec![Scalar::Int(1), Scalar::Text("a".into())]).check(&typed_fields(), false), Ok(()), "{name}");
        }
        assert_eq!(is_in("j", vec![Scalar::Int(1)]).check(&typed_fields(), true), Err(ExprError::JsonOperand { field: "j".into() }));
        assert_eq!(is_in("nope", vec![]).check(&typed_fields(), true), Err(ExprError::UnknownField("nope".into())));
        for first in [Expr::Value(Scalar::Int(1)), Expr::IsNull(Box::new(field("t")))] {
            assert_eq!(Expr::In(Box::new(first), vec![]).check(&typed_fields(), true), Err(ExprError::InNeedsAnOperand));
        }
        // A user value is a first operand of a rule (the core's manager roles), never of a filter.
        let role_in = || Expr::In(Box::new(Expr::User("role".into())), vec![Scalar::Text("owner".into())]);
        assert_eq!(role_in().check(&typed_fields(), true), Ok(()));
        assert_eq!(role_in().check(&typed_fields(), false), Err(ExprError::UserNotAllowed));
        assert_eq!(
            Expr::In(Box::new(Expr::User("name".into())), vec![]).check(&typed_fields(), true),
            Err(ExprError::UnknownUserValue("name".into()))
        );
        let literals = |count: i64| (0..count).map(Scalar::Int).collect::<Vec<_>>();
        assert_eq!(is_in("n", literals(100)).check(&typed_fields(), true), Ok(()));
        assert_eq!(is_in("n", literals(101)).check(&typed_fields(), true), Err(ExprError::TooManyLiterals(101)));
        // each literal is a node
        assert_eq!(Expr::And(vec![is_in("n", literals(100)), is_in("n", literals(100))]).check(&typed_fields(), true), Ok(()));
        let three = Expr::And(vec![is_in("n", literals(100)), is_in("n", literals(100)), is_in("n", literals(100))]);
        assert_eq!(three.check(&typed_fields(), true), Err(ExprError::TooLarge));
    }

    #[test]
    fn in_sql_binds_each_literal_and_an_empty_list_is_false() {
        let (sql, params) = is_in("t", vec![Scalar::Text("x'; DROP TABLE notes;--".into()), Scalar::Null]).to_sql(&user());
        assert!(!sql.contains("DROP") && !sql.contains(" IN "), "{sql}");
        assert!(params.contains(&Scalar::Text("x'; DROP TABLE notes;--".into())) && params.contains(&Scalar::Null), "{params:?}");
        assert_eq!(is_in("t", vec![]).to_sql(&user()), ("(CASE WHEN \"t\" IS NULL THEN NULL ELSE 0 END)".to_string(), vec![]));
    }

    #[test]
    fn in_with_another_first_operand_or_a_long_list_fails_closed() {
        let not_a_field = Expr::Not(Box::new(Expr::In(Box::new(Expr::Value(Scalar::Int(1))), vec![Scalar::Int(2)])));
        let long = Expr::Not(Box::new(is_in("n", (0..101).map(Scalar::Int).collect())));
        for bad in [not_a_field, long] {
            assert!(!bad.eval(&row(&[("n", Scalar::Int(500))]), &user()));
            assert_eq!(bad.to_sql(&user()), ("(0)".to_string(), vec![]));
        }
    }

    /// A message of `check` names an operator or a key as the JSON form spells it.
    #[test]
    fn check_messages_use_the_names_of_the_json_form() {
        let message = |expr: Expr| expr.check(&typed_fields(), true).unwrap_err().to_string();
        assert_eq!(
            message(compare(Expr::Lte, field("b"), Expr::Value(Scalar::Int(1)))),
            r#"field "b" cannot be compared with "_lte"; a bool, enum or relation field has "_eq" and "_neq" only"#
        );
        assert_eq!(
            message(compare(Expr::Gt, field("n"), Expr::Value(Scalar::Null))),
            r#"a null literal cannot be compared with "_gt"; use "_is_null""#
        );
        assert_eq!(message(is_in("n", vec![Scalar::Null])), r#"a list cannot hold null: use "_is_null""#);
        assert_eq!(message(Expr::IsNull(Box::new(Expr::Value(Scalar::Int(1))))), r#""_is_null" needs a field or a user value"#);
        assert_eq!(message(Expr::In(Box::new(Expr::Value(Scalar::Int(1))), vec![])), r#""_in" needs a field or a user value"#);
        assert_eq!(message(is_in("n", (0..101).map(Scalar::Int).collect())), r#""_in" has 101 literals; at most 100"#);
        assert_eq!(message(Expr::Field("n".into())), r#"a filter or rule must be a comparison, or "_and", "_or" or "_not" of comparisons"#);
    }

    #[test]
    fn user_role_is_the_role_as_text() {
        let admin = crate::scalar::test_user(crate::test_id("alice"), "admin");
        let is_admin = eq(Expr::User("role".into()), Expr::Value(Scalar::Text("admin".into())));
        assert!(is_admin.eval(&Row::new(), &admin));
        assert!(!is_admin.eval(&Row::new(), &user()));
        let (sql, params) = is_admin.to_sql(&admin);
        assert!(params.contains(&Scalar::Text("admin".into())), "{sql} {params:?}");
        let role_field = eq(field("t"), Expr::User("role".into()));
        assert!(role_field.eval(&row(&[("t", Scalar::Text("member".into()))]), &user()));
        assert_eq!(is_admin.check(&typed_fields(), true), Ok(()));
        assert_eq!(is_admin.check(&typed_fields(), false), Err(ExprError::UserNotAllowed));
        let name = eq(Expr::User("name".into()), Expr::Value(Scalar::Null));
        assert_eq!(name.check(&typed_fields(), true), Err(ExprError::UnknownUserValue("name".into())));
        assert!(!name.eval(&Row::new(), &user()), "an unknown user value fails closed");
        assert_eq!(name.to_sql(&user()), ("(0)".to_string(), vec![]));
    }
}
