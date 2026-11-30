//! One expression tree for access rules and subscription filters.
//! It compiles to SQL (for a query) and evaluates in memory (for a change event); both must agree.
use std::{cmp::Ordering, collections::BTreeSet};

use serde::{Deserialize, Serialize};

pub use crate::scalar::User;
use crate::scalar::{Row, Scalar};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Expr {
    Field(String),
    User(String),
    Value(Scalar),
    Eq(Box<Expr>, Box<Expr>),
    Ne(Box<Expr>, Box<Expr>),
    Lt(Box<Expr>, Box<Expr>),
    Lte(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    Gte(Box<Expr>, Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ExprError {
    #[error("unknown field \"{0}\"")]
    UnknownField(String),
    #[error("a filter cannot use a user value")]
    UserNotAllowed,
    #[error("unknown user value \"{0}\"; the only one is \"id\"")]
    UnknownUserValue(String),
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

fn number(value: &Scalar) -> f64 {
    match value {
        Scalar::Bool(b) => f64::from(u8::from(*b)),
        Scalar::Int(i) => *i as f64,
        Scalar::Real(r) => *r,
        _ => 0.0,
    }
}

/// `None` when the two values are of different kinds or one is null.
fn compare(a: &Scalar, b: &Scalar) -> Option<Ordering> {
    match (kind(a), kind(b)) {
        (Kind::Number, Kind::Number) => number(a).partial_cmp(&number(b)),
        (Kind::Text, Kind::Text) => match (a, b) {
            (Scalar::Text(x), Scalar::Text(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
            _ => None,
        },
        _ => None,
    }
}

fn equal(a: &Scalar, b: &Scalar) -> bool {
    match (kind(a), kind(b)) {
        (Kind::Null, Kind::Null) => true,
        _ => compare(a, b) == Some(Ordering::Equal),
    }
}

/// SQL text and the values it binds, in the order the `?` marks appear.
struct Sql {
    text: String,
    params: Vec<Scalar>,
}

impl Sql {
    fn new(text: impl Into<String>, params: Vec<Scalar>) -> Self {
        Sql { text: text.into(), params }
    }

    /// SQL for a value's kind: 'n' for a number, else SQLite's type name.
    /// The operand text appears twice, so its values are bound twice.
    fn kind(&self) -> Sql {
        let operand = &self.text;
        let text = format!("(CASE typeof({operand}) WHEN 'integer' THEN 'n' WHEN 'real' THEN 'n' ELSE typeof({operand}) END)");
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
    /// Checks the tree against a collection: each field exists; `user` only where it is permitted.
    pub fn check(&self, fields: &BTreeSet<String>, allow_user: bool) -> Result<(), ExprError> {
        match self {
            Expr::Field(name) if !fields.contains(name) => Err(ExprError::UnknownField(name.clone())),
            Expr::User(_) if !allow_user => Err(ExprError::UserNotAllowed),
            Expr::User(key) if key != "id" => Err(ExprError::UnknownUserValue(key.clone())),
            Expr::Field(_) | Expr::User(_) | Expr::Value(_) => Ok(()),
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                a.check(fields, allow_user)?;
                b.check(fields, allow_user)
            }
            Expr::And(items) | Expr::Or(items) => items.iter().try_for_each(|item| item.check(fields, allow_user)),
            Expr::Not(inner) => inner.check(fields, allow_user),
        }
    }

    fn operand(&self, row: &Row, user: &User) -> Scalar {
        match self {
            Expr::Field(name) => row.get(name).cloned().unwrap_or(Scalar::Null),
            Expr::User(_) => Scalar::Text(user.id.clone()),
            Expr::Value(value) => value.clone(),
            // a nested condition as an operand is its truth value
            other => Scalar::Bool(other.eval(row, user)),
        }
    }

    pub fn eval(&self, row: &Row, user: &User) -> bool {
        let ordered = |a: &Expr, b: &Expr, accept: fn(Ordering) -> bool| {
            compare(&a.operand(row, user), &b.operand(row, user)).is_some_and(accept)
        };
        match self {
            Expr::Eq(a, b) => equal(&a.operand(row, user), &b.operand(row, user)),
            Expr::Ne(a, b) => !equal(&a.operand(row, user), &b.operand(row, user)),
            Expr::Lt(a, b) => ordered(a, b, |o| o == Ordering::Less),
            Expr::Lte(a, b) => ordered(a, b, |o| o != Ordering::Greater),
            Expr::Gt(a, b) => ordered(a, b, |o| o == Ordering::Greater),
            Expr::Gte(a, b) => ordered(a, b, |o| o != Ordering::Less),
            Expr::And(items) => items.iter().all(|item| item.eval(row, user)),
            Expr::Or(items) => items.iter().any(|item| item.eval(row, user)),
            Expr::Not(inner) => !inner.eval(row, user),
            // a bare operand as a condition: true for a number that is not 0
            operand => matches!(kind(&operand.operand(row, user)), Kind::Number) && number(&operand.operand(row, user)) != 0.0,
        }
    }

    /// SQL text with `?` placeholders, and the values to bind, in order. Call `check` first:
    /// a field name goes into the text as a quoted identifier.
    pub fn to_sql(&self, user: &User) -> (String, Vec<Scalar>) {
        let sql = self.condition_sql(user);
        (sql.text, sql.params)
    }

    fn operand_sql(&self, user: &User) -> Sql {
        match self {
            Expr::Field(name) => Sql::new(format!("\"{name}\""), vec![]),
            Expr::User(_) => Sql::new("?", vec![Scalar::Text(user.id.clone())]),
            Expr::Value(value) => Sql::new("?", vec![value.clone()]),
            other => other.condition_sql(user),
        }
    }

    fn comparison_sql(a: &Expr, b: &Expr, user: &User, template: &str) -> Sql {
        let (left, right) = (a.operand_sql(user), b.operand_sql(user));
        let (left_kind, right_kind) = (left.kind(), right.kind());
        // An ordering template also needs the left kind a second time, to refuse null; it names the parts in this order.
        if template.contains("'null'") {
            join(template, &[&left_kind, &right_kind, &left_kind, &left, &right])
        } else {
            join(template, &[&left_kind, &right_kind, &left, &right])
        }
    }

    fn condition_sql(&self, user: &User) -> Sql {
        let ordered = |a: &Expr, b: &Expr, op: &str| {
            let template = format!("({{}} = {{}} AND {{}} <> 'null' AND {{}} {op} {{}})");
            Expr::comparison_sql(a, b, user, &template)
        };
        let equal = |a: &Expr, b: &Expr| Expr::comparison_sql(a, b, user, "({} = {} AND {} IS {})");
        let list = |items: &[Expr], glue: &str| {
            let parts: Vec<Sql> = items.iter().map(|item| item.condition_sql(user)).collect();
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
            Expr::And(items) if items.is_empty() => Sql::new("(1)", vec![]),
            Expr::Or(items) if items.is_empty() => Sql::new("(0)", vec![]),
            Expr::And(items) => list(items, " AND "),
            Expr::Or(items) => list(items, " OR "),
            Expr::Not(inner) => {
                let inner = inner.condition_sql(user);
                Sql::new(format!("(NOT {})", inner.text), inner.params)
            }
            operand => {
                let value = operand.operand_sql(user);
                join("({} = 'n' AND {} <> 0)", &[&value.kind(), &value])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scalar::{Row, Scalar};

    fn row(pairs: &[(&str, Scalar)]) -> Row {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    fn user() -> User {
        User { id: "alice".into() }
    }

    #[test]
    fn json_form_round_trips() {
        let json = r#"{"or":[{"eq":[{"field":"private"},{"value":false}]},{"eq":[{"field":"owner"},{"user":"id"}]}]}"#;
        let expr: Expr = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&expr).unwrap(), json);
    }

    #[test]
    fn eq_and_ne_are_null_safe() {
        let both_null = Expr::Eq(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Null)));
        assert!(both_null.eval(&row(&[("a", Scalar::Null)]), &user()));
        assert!(!both_null.eval(&row(&[("a", Scalar::Int(1))]), &user()));
        let ne = Expr::Ne(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Null)));
        assert!(ne.eval(&row(&[("a", Scalar::Int(1))]), &user()));
    }

    #[test]
    fn ordering_with_null_is_false() {
        let lt = Expr::Lt(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Int(5))));
        assert!(!lt.eval(&row(&[("a", Scalar::Null)]), &user()));
        assert!(lt.eval(&row(&[("a", Scalar::Int(4))]), &user()));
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

    #[test]
    fn empty_and_is_true_and_empty_or_is_false() {
        assert!(Expr::And(vec![]).eval(&Row::new(), &user()));
        assert!(!Expr::Or(vec![]).eval(&Row::new(), &user()));
    }

    #[test]
    fn user_value_resolves() {
        let mine = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
        assert!(mine.eval(&row(&[("owner", Scalar::Text("alice".into()))]), &user()));
        assert!(!mine.eval(&row(&[("owner", Scalar::Text("bob".into()))]), &user()));
    }

    #[test]
    fn check_rejects_an_unknown_field_and_a_user_node_in_a_filter() {
        let fields: std::collections::BTreeSet<String> = ["title".to_string()].into();
        assert_eq!(Expr::Field("nope".into()).check(&fields, true), Err(ExprError::UnknownField("nope".into())));
        assert_eq!(Expr::User("id".into()).check(&fields, false), Err(ExprError::UserNotAllowed));
        assert_eq!(Expr::User("email".into()).check(&fields, true), Err(ExprError::UnknownUserValue("email".into())));
    }

    #[test]
    fn to_sql_binds_every_value() {
        let expr = Expr::Eq(Box::new(Expr::Field("title".into())), Box::new(Expr::Value(Scalar::Text("x'; DROP TABLE notes;--".into()))));
        let (sql, params) = expr.to_sql(&user());
        assert!(!sql.contains("DROP"), "{sql}");
        assert!(params.contains(&Scalar::Text("x'; DROP TABLE notes;--".into())));
    }
}
