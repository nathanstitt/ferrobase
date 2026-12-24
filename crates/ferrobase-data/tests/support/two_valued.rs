//! The two-valued evaluator of the server before three-valued logic (commit d5812a9), kept as the reference of
//! the proof "the change never allows more" (spec section 3.3). Do not change it to follow the engine.
use std::cmp::Ordering;

use ferrobase_data::{Expr, Row, Scalar, SessionField, User};

/// What `Expr::eval` gave before the change, for a tree that passes `check_shape`.
pub fn eval_two_valued(expr: &Expr, row: &Row, user: &User) -> bool {
    eval_condition(expr, row, user)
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
fn compare(a: &Scalar, b: &Scalar) -> Option<Ordering> {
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

fn equal(a: &Scalar, b: &Scalar) -> bool {
    match (kind(a), kind(b)) {
        (Kind::Null, Kind::Null) => true,
        _ => compare(a, b) == Some(Ordering::Equal),
    }
}

fn operand(expr: &Expr, row: &Row, user: &User) -> Option<Scalar> {
    match expr {
        Expr::Field(name) => row.get(name).map_or(Some(Scalar::Null), |value| Scalar::try_from(value).ok()),
        Expr::User(key) => user_value(key, user),
        Expr::Session(SessionField::Mfa) => Some(Scalar::Bool(user.session.mfa)),
        Expr::Session(SessionField::Kind) => Some(Scalar::Text(user.session.kind.as_str().to_string())),
        Expr::Session(SessionField::Package) => Some(user.session.package.clone().map_or(Scalar::Null, Scalar::Text)),
        Expr::Session(SessionField::Reason) => Some(user.session.reason.clone().map_or(Scalar::Null, Scalar::Text)),
        Expr::Value(value) => Some(value.clone()),
        Expr::Masked { .. } => panic!("the proof makes no masked operand"),
        _ => Some(Scalar::Null),
    }
}

fn eval_condition(expr: &Expr, row: &Row, user: &User) -> bool {
    let operands = |a: &Expr, b: &Expr| operand(a, row, user).zip(operand(b, row, user));
    let ordered =
        |a: &Expr, b: &Expr, accept: fn(Ordering) -> bool| operands(a, b).is_some_and(|(x, y)| compare(&x, &y).is_some_and(accept));
    match expr {
        Expr::Eq(a, b) => operands(a, b).is_some_and(|(x, y)| equal(&x, &y)),
        Expr::Ne(a, b) => operands(a, b).is_some_and(|(x, y)| !equal(&x, &y)),
        Expr::Lt(a, b) => ordered(a, b, |o| o == Ordering::Less),
        Expr::Lte(a, b) => ordered(a, b, |o| o != Ordering::Greater),
        Expr::Gt(a, b) => ordered(a, b, |o| o == Ordering::Greater),
        Expr::Gte(a, b) => ordered(a, b, |o| o != Ordering::Less),
        Expr::In(a, literals) => operand(a, row, user).is_some_and(|x| literals.iter().any(|literal| equal(&x, literal))),
        Expr::IsNull(a) => operand(a, row, user).is_some_and(|x| kind(&x) == Kind::Null),
        Expr::And(items) => items.iter().all(|item| eval_condition(item, row, user)),
        Expr::Or(items) => items.iter().any(|item| eval_condition(item, row, user)),
        Expr::Not(inner) => !eval_condition(inner, row, user),
        Expr::Field(_) | Expr::User(_) | Expr::Session(_) | Expr::Value(_) | Expr::Masked { .. } => false,
    }
}
