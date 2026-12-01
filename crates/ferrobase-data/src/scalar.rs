//! The values of a row.
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::names::UserId;

/// One value of a row. In JSON it is a plain value: null, a boolean, a number or a string.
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
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Null => Ok(Scalar::Null),
            serde_json::Value::Bool(value) => Ok(Scalar::Bool(value)),
            serde_json::Value::String(value) => Ok(Scalar::Text(value)),
            serde_json::Value::Number(number) => match (number.as_i64(), number.as_f64()) {
                (Some(int), _) => Ok(Scalar::Int(int)),
                (None, Some(real)) => Ok(Scalar::Real(real)),
                (None, None) => Err(D::Error::custom("a row value must be a string, a number, a boolean or null")),
            },
            _ => Err(D::Error::custom("a row value must be a string, a number, a boolean or null")),
        }
    }
}

/// A row: field name to value. A stored row also has `_version`, the number of changes it has had.
pub type Row = BTreeMap<String, Scalar>;

/// The calling user. The slice has only an id.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    /// The user's id, as the rules see it in `{"user": "id"}`.
    pub id: UserId,
}

impl rusqlite::ToSql for Scalar {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, Value, ValueRef};
        Ok(match self {
            Scalar::Null => ToSqlOutput::Owned(Value::Null),
            Scalar::Bool(value) => ToSqlOutput::Owned(Value::Integer(i64::from(*value))),
            Scalar::Int(value) => ToSqlOutput::Owned(Value::Integer(*value)),
            Scalar::Real(value) => ToSqlOutput::Owned(Value::Real(*value)),
            Scalar::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
        })
    }
}
