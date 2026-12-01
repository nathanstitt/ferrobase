//! The values of a row, and the literal values of a rule.
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::names::UserId;

/// A literal of a rule or a filter, and a value that a rule compares. In JSON it is a plain value:
/// null, a boolean, a number or a string.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Scalar {
    /// Null.
    Null,
    /// A boolean; SQLite stores it as 0 or 1.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A floating-point number.
    Real(f64),
    /// Text.
    Text(String),
}

/// Written by hand: serde's derived untagged Deserialize fails for a fraction when serde_json's
/// `arbitrary_precision` feature is on, and cargo turns that feature on for the whole workspace.
/// A number that `as_i64` accepts is an Int; any other number (a fraction, an exponent such as `1e3`, or a
/// value beyond i64) is a Real. Both serde_json modes give the same answer.
impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Scalar, D::Error> {
        use serde::de::Error;
        scalar_from_json(serde_json::Value::deserialize(deserializer)?)
            .map_err(|_| D::Error::custom("a literal must be a string, a number, a boolean or null"))
    }
}

/// A JSON value as a `Scalar`. An array, an object or a number that is not usable comes back as the error.
fn scalar_from_json(value: serde_json::Value) -> Result<Scalar, serde_json::Value> {
    match value {
        serde_json::Value::Null => Ok(Scalar::Null),
        serde_json::Value::Bool(value) => Ok(Scalar::Bool(value)),
        serde_json::Value::String(value) => Ok(Scalar::Text(value)),
        serde_json::Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(int), _) => Ok(Scalar::Int(int)),
            (None, Some(real)) => Ok(Scalar::Real(real)),
            (None, None) => Err(serde_json::Value::Number(number)),
        },
        other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => Err(other),
    }
}

/// One value of a row. In JSON it is the plain value: null, a boolean, a number, a string, or for a
/// `json` field any JSON value.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Value {
    /// Null.
    Null,
    /// A boolean; SQLite stores it as 0 or 1.
    Bool(bool),
    /// An integer; also the value of a `date` field (milliseconds since 1970 UTC).
    Int(i64),
    /// A floating-point number.
    Real(f64),
    /// Text; also the value of an `enum` field and of a `relation` field.
    Text(String),
    /// The value of a `json` field. SQLite stores it as its JSON text.
    Json(serde_json::Value),
}

/// Written by hand, for the reason given on `Scalar`'s Deserialize. See `Value::from_json`: any JSON
/// value reads, so a row parses whatever its values are, and the write path checks each value
/// against its field.
impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
        serde_json::Value::deserialize(deserializer).map(Value::from_json)
    }
}

impl Value {
    /// A JSON value from a client or a hook, before the schema is known: null, a boolean, a string or
    /// a number becomes the plain value (a number that `as_i64` accepts is an `Int`, any other usable
    /// number a `Real`); an array, an object or a number beyond f64 stays `Json`. The write path then
    /// converts the value for its field: a plain value for a `json` field becomes `Json`, and `Json`
    /// for any other field is refused.
    #[must_use]
    pub fn from_json(json: serde_json::Value) -> Value {
        scalar_from_json(json).map_or_else(Value::Json, Value::from)
    }
}

impl From<Scalar> for Value {
    fn from(scalar: Scalar) -> Value {
        match scalar {
            Scalar::Null => Value::Null,
            Scalar::Bool(value) => Value::Bool(value),
            Scalar::Int(value) => Value::Int(value),
            Scalar::Real(value) => Value::Real(value),
            Scalar::Text(value) => Value::Text(value),
        }
    }
}

/// A `json` value is not a `Scalar`: a rule cannot compare one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a json value cannot be a rule operand")]
pub struct NotAScalar;

impl TryFrom<&Value> for Scalar {
    type Error = NotAScalar;

    fn try_from(value: &Value) -> Result<Scalar, NotAScalar> {
        Ok(match value {
            Value::Null => Scalar::Null,
            Value::Bool(value) => Scalar::Bool(*value),
            Value::Int(value) => Scalar::Int(*value),
            Value::Real(value) => Scalar::Real(*value),
            Value::Text(value) => Scalar::Text(value.clone()),
            Value::Json(_) => return Err(NotAScalar),
        })
    }
}

/// A row: field name to value. A stored row also has `_version`, the number of changes it has had.
pub type Row = BTreeMap<String, Value>;

/// The calling user. The slice has only an id.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    /// The user's id, as the rules see it in `{"user": "id"}`.
    pub id: UserId,
}

impl rusqlite::ToSql for Scalar {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, Value as Sql, ValueRef};
        Ok(match self {
            Scalar::Null => ToSqlOutput::Owned(Sql::Null),
            Scalar::Bool(value) => ToSqlOutput::Owned(Sql::Integer(i64::from(*value))),
            Scalar::Int(value) => ToSqlOutput::Owned(Sql::Integer(*value)),
            Scalar::Real(value) => ToSqlOutput::Owned(Sql::Real(*value)),
            Scalar::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
        })
    }
}

/// A `json` value is stored as its JSON text.
impl rusqlite::ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, Value as Sql, ValueRef};
        Ok(match self {
            Value::Null => ToSqlOutput::Owned(Sql::Null),
            Value::Bool(value) => ToSqlOutput::Owned(Sql::Integer(i64::from(*value))),
            Value::Int(value) => ToSqlOutput::Owned(Sql::Integer(*value)),
            Value::Real(value) => ToSqlOutput::Owned(Sql::Real(*value)),
            Value::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
            Value::Json(value) => ToSqlOutput::Owned(Sql::Text(value.to_string())),
        })
    }
}
