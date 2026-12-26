//! The values of a row, and the literal values of a rule.
use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    names::UserId,
    schema::{Field, FieldType},
};

/// The valid range of a `date`: the range of a JavaScript `Date`, in milliseconds either side of 1970.
/// The smallest date is the negative of it. The table's `CHECK` holds the same range.
pub const MAX_DATE: i64 = 8_640_000_000_000_000;

/// The valid range of an `int`: JavaScript's `Number.MAX_SAFE_INTEGER` (2^53 - 1). Every client is
/// JavaScript, and a hook gets a row as JavaScript values, so a larger integer would be rounded. The
/// smallest int is the negative of it. The table's `CHECK` holds the same range.
pub const MAX_INT: i64 = 9_007_199_254_740_991;

/// The deepest nesting of arrays and objects that a `json` value may have: `[[1]]` is 2 deep, a plain
/// value 0. It keeps every stored value well inside serde_json's recursion limit of 128, which a frame
/// that carries the value must also pass.
pub const MAX_JSON_DEPTH: usize = 64;

/// True when the value nests arrays and objects at most `MAX_JSON_DEPTH` deep and a JavaScript
/// number holds each of its numbers exactly (see [`javascript_number`]). It walks the value with a
/// stack on the heap, so a value built in Rust (by a hook) of any depth cannot overflow the call stack.
pub(crate) fn json_fits(value: &serde_json::Value) -> bool {
    let mut pending: Vec<(&serde_json::Value, usize)> = vec![(value, 0)];
    while let Some((value, depth)) = pending.pop() {
        let inner = depth + 1;
        match value {
            serde_json::Value::Array(_) | serde_json::Value::Object(_) if inner > MAX_JSON_DEPTH => return false,
            serde_json::Value::Array(items) => pending.extend(items.iter().map(|item| (item, inner))),
            serde_json::Value::Object(fields) => pending.extend(fields.values().map(|field| (field, inner))),
            serde_json::Value::Number(number) if !javascript_number(number) => return false,
            _ => {}
        }
    }
    true
}

/// `MAX_INT` as an f64; 2^53 - 1 is exact in an f64.
const MAX_INT_F64: f64 = 9_007_199_254_740_991.0;

/// From this magnitude on, JavaScript writes a number with an exponent (`1e+21`), not as an integer.
const JAVASCRIPT_EXPONENT_FROM: f64 = 1e21;

/// True when a JavaScript number holds the number, so that a client and a hook (which get it through
/// `JSON.parse`) see the value that was sent: it is finite, and it is not an integer outside the safe
/// range, written as an integer (`9007199254740993`) or as one that JavaScript writes back as an
/// integer (`1.5e16` comes back from a hook as `15000000000000000`). Other numbers keep their value,
/// although a hook may give back other text for them (`1.50` becomes `1.5`).
fn javascript_number(number: &serde_json::Number) -> bool {
    let text = number.to_string();
    let Ok(value) = text.parse::<f64>() else { return false };
    if !value.is_finite() {
        return false;
    }
    if !text.contains(['.', 'e', 'E']) {
        return text.parse::<i64>().is_ok_and(|int| (-MAX_INT..=MAX_INT).contains(&int));
    }
    !(value.fract() == 0.0 && value.abs() > MAX_INT_F64 && value.abs() < JAVASCRIPT_EXPONENT_FROM)
}

fn type_name(field_type: &FieldType) -> String {
    match field_type {
        FieldType::Text | FieldType::Relation { .. } => "text without a NUL character".into(),
        FieldType::File(_) => "a file id (a ULID of 26 characters)".into(),
        FieldType::Yjs(_) => "a document id (a ULID of 26 characters)".into(),
        FieldType::Int => format!("an integer from {} to {MAX_INT}", -MAX_INT),
        FieldType::Real => "a number".into(),
        FieldType::Bool => "a boolean".into(),
        FieldType::Date => format!("a date: an integer of milliseconds from {} to {MAX_DATE}", -MAX_DATE),
        FieldType::Enum(values) => {
            let list: Vec<String> = values.iter().map(|value| format!("\"{value}\"")).collect();
            format!("one of {}", list.join(", "))
        }
        FieldType::Json => format!("a JSON value nested at most {MAX_JSON_DEPTH} deep whose numbers a JavaScript number holds exactly"),
    }
}

/// Why a value does not fit its field, as `must be ...`, or `None` when it fits. The value must be
/// normalized for its field first (the write path's `normalize_value`). The one rule for a row value
/// (of an insert, an update or a hook) and for a default: the int and date ranges, the enum values,
/// the depth and the numbers of a json value, and text without a NUL character (SQL text functions stop at a NUL, and
/// no SQL literal can hold one). The value also stays within the `max_bytes` of its field ([`limit_problem`]).
pub(crate) fn value_problem(field: &Field, value: &Value) -> Option<String> {
    limit_problem(field, value).or_else(|| type_problem(field, value))
}

/// Why a value is above the `max_bytes` of its field, or `None`. It counts what the store gets: the UTF-8 bytes of a
/// text, and the bytes of the JSON text of a `json` value (a stored value: its stored text). A value of a `json` field
/// that is not normalized yet counts as its normalized form: the write path calls this before the first guard.
pub(crate) fn limit_problem(field: &Field, value: &Value) -> Option<String> {
    let max = field.max_bytes?;
    let (bytes, what) = match (&field.field_type, value) {
        (_, Value::Null) | (FieldType::Json, Value::Json(serde_json::Value::Null)) => return None,
        (FieldType::Json, Value::Text(text)) => (json_bytes(text), "JSON text"),
        (FieldType::Json, Value::Bool(flag)) => (json_bytes(flag), "JSON text"),
        (FieldType::Json, Value::Int(int)) => (json_bytes(int), "JSON text"),
        (FieldType::Json, Value::Real(real)) => (json_bytes(real), "JSON text"),
        (_, Value::Text(text)) => (text.len(), "text"),
        (_, Value::Json(_) | Value::StoredJson(_)) => (text_bytes(value), "JSON text"),
        _ => return None,
    };
    u64::try_from(bytes).map_or(true, |bytes| bytes > max).then(|| format!("is {bytes} bytes of {what}; the most is {max}"))
}

/// [`value_problem`] with no look at the `max_bytes` of the field: for a field that a write does not write.
pub(crate) fn type_problem(field: &Field, value: &Value) -> Option<String> {
    let fits = match (&field.field_type, value) {
        (_, Value::Null) => return (!field.nullable()).then(|| "cannot be null".into()),
        (FieldType::Int, Value::Int(int)) => (-MAX_INT..=MAX_INT).contains(int),
        (FieldType::Date, Value::Int(ms)) => (-MAX_DATE..=MAX_DATE).contains(ms),
        (FieldType::Enum(values), Value::Text(text)) => values.contains(text),
        (FieldType::Json, Value::Json(json)) => json_fits(json),
        // A stored value is not checked again (ruling R1 of G118): an update that does not name the field builds no
        // value of it.
        (FieldType::Json, Value::StoredJson(_)) => true,
        (FieldType::Text | FieldType::Relation { .. }, Value::Text(text)) => !text.contains('\0'),
        (FieldType::File(_) | FieldType::Yjs(_), Value::Text(text)) => crate::names::is_ulid(text),
        (FieldType::Real, Value::Real(_)) | (FieldType::Bool, Value::Bool(_)) => true,
        _ => false,
    };
    (!fits).then(|| format!("must be {}", type_name(&field.field_type)))
}

/// A stored value that its field cannot hold: the table lacks a constraint, or raw SQL wrote it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoredValueError {
    /// A stored text value is not valid UTF-8.
    #[error("a stored text value is not valid UTF-8")]
    Utf8(#[source] std::str::Utf8Error),
    /// The SQLite type of the value does not fit the field type.
    #[error("a stored {stored} value does not fit the field type {expected}")]
    Mismatch {
        /// SQLite's type of the stored value.
        stored: rusqlite::types::Type,
        /// The field type.
        expected: &'static str,
    },
    /// The value has the right SQLite type, but the field cannot hold it: a bool other than 0 or 1, an
    /// int outside JavaScript's safe integers, a date outside the range of a JavaScript `Date`, or
    /// text that is not one of the enum values.
    #[error("a stored value is not a value of the field type {expected}")]
    OutOfRange {
        /// The field type.
        expected: &'static str,
    },
    /// The stored text of a `json` field is not valid JSON.
    #[error("a stored value of a json field is not valid JSON")]
    Json(#[source] serde_json::Error),
}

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

/// The value of a `json` field as SQLite stored it: its JSON text, kept until code needs the value. A row can hold
/// megabytes of JSON, and a write or a reassign that does not name the field must not build a value of it.
///
/// Only `Value::from_stored` makes one, after `stored_json` checked the text with the parse of today but with no value
/// built (see `Checked`), so the text is always valid JSON. A clone shares the text.
#[derive(Debug, Clone)]
pub struct StoredJson(Arc<str>);

/// The value of the stored text of a `json` field. `ferrobase_json::check_text` refuses a key that serde_json reads as
/// its own marker; then the check accepts exactly what a parse into a `serde_json::Value` accepts: also its recursion
/// limit and its check of `\u` escapes.
fn stored_json(text: &str) -> Result<Value, serde_json::Error> {
    ferrobase_json::check_text(text.as_bytes())?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    Checked::deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(Value::StoredJson(StoredJson(Arc::from(text))))
}

impl StoredJson {
    /// The JSON text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.0
    }

    /// The JSON value, parsed from the text on each call.
    ///
    /// # Errors
    ///
    /// The error of the parse. The check accepts what the parse accepts, so a value that `Value::from_stored` made is
    /// expected not to fail. Callers still map the error.
    pub fn value(&self) -> Result<serde_json::Value, serde_json::Error> {
        ferrobase_json::from_str(self.text())
    }
}

/// The JSON of the parsed value, so that it is the JSON of before the text was kept (compact, each number with its
/// text). The value lives only while it is written.
impl Serialize for StoredJson {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error;
        self.value().map_err(S::Error::custom)?.serialize(serializer)
    }
}

/// A JSON value that was checked and not kept. It goes through `deserialize_any`, as the Deserialize of
/// `serde_json::Value` does, so it has the same recursion limit and the same check of strings. `IgnoredAny` skips a value
/// with neither check, so it accepts a text that a parse refuses.
struct Checked;

impl<'de> Deserialize<'de> for Checked {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Checked, D::Error> {
        deserializer.deserialize_any(CheckedVisitor)
    }
}

struct CheckedVisitor;

impl<'de> serde::de::Visitor<'de> for CheckedVisitor {
    type Value = Checked;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_i128<E>(self, _: i128) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_u128<E>(self, _: u128) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_str<E>(self, _: &str) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_unit<E>(self) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_none<E>(self) -> Result<Checked, E> {
        Ok(Checked)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Checked, D::Error> {
        Checked::deserialize(deserializer)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut items: A) -> Result<Checked, A::Error> {
        while items.next_element::<Checked>()?.is_some() {}
        Ok(Checked)
    }

    /// Also a number: with `arbitrary_precision`, serde_json gives a number as a map of one entry to its text.
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut fields: A) -> Result<Checked, A::Error> {
        while fields.next_entry::<Checked, Checked>()?.is_some() {}
        Ok(Checked)
    }
}

/// One value of a row. In JSON it is the plain value: null, a boolean, a number, a string, or for a
/// `json` field any JSON value.
#[derive(Debug, Clone, Serialize)]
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
    /// The value of a `json` field as read from the database: its text, not yet parsed.
    StoredJson(StoredJson),
}

/// Written by hand for `StoredJson`: two stored values are equal when their texts are, else (and against `Json`) when
/// their parsed values are (`serde_json::Value`'s `==`, which compares a number by its text). A text that does not parse
/// is equal to nothing. Each other pair compares as a derive would.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Real(a), Value::Real(b)) => a == b,
            (Value::Text(a), Value::Text(b)) => a == b,
            (Value::Json(a), Value::Json(b)) => a == b,
            (Value::StoredJson(a), Value::StoredJson(b)) => {
                a.text() == b.text() || a.value().is_ok_and(|a| b.value().is_ok_and(|b| a == b))
            }
            (Value::StoredJson(stored), Value::Json(json)) | (Value::Json(json), Value::StoredJson(stored)) => {
                stored.value().is_ok_and(|stored| stored == *json)
            }
            _ => false,
        }
    }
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

impl Value {
    /// The value that SQLite stored for a field of this type, as a row holds it: 0 and 1 become a
    /// boolean, an integer for a real field a real, and the text of a `json` field its JSON value.
    /// The one conversion for snapshots and for change events, so that both give the same row.
    ///
    /// # Errors
    ///
    /// A value that the field cannot hold: another SQLite type, a bool other than 0 or 1, an int or a
    /// date out of range, text that is not an enum value or not valid UTF-8, or json text that does not parse.
    pub fn from_stored(field_type: &FieldType, stored: rusqlite::types::ValueRef<'_>) -> Result<Value, StoredValueError> {
        use rusqlite::types::ValueRef;
        let text = |t| std::str::from_utf8(t).map_err(StoredValueError::Utf8);
        let out_of_range = || StoredValueError::OutOfRange { expected: field_type.name() };
        Ok(match (stored, field_type) {
            (ValueRef::Null, _) => Value::Null,
            (ValueRef::Integer(i), FieldType::Int) if (-MAX_INT..=MAX_INT).contains(&i) => Value::Int(i),
            (ValueRef::Integer(i), FieldType::Date) if (-MAX_DATE..=MAX_DATE).contains(&i) => Value::Int(i),
            (ValueRef::Integer(0), FieldType::Bool) => Value::Bool(false),
            (ValueRef::Integer(1), FieldType::Bool) => Value::Bool(true),
            (ValueRef::Integer(_), FieldType::Int | FieldType::Date | FieldType::Bool) => return Err(out_of_range()),
            #[expect(
                clippy::cast_precision_loss,
                reason = "a real field holds an f64 like SQLite's REAL; an integer beyond 2^53 rounds, as SQLite rounds it"
            )]
            (ValueRef::Integer(i), FieldType::Real) => Value::Real(i as f64),
            (ValueRef::Real(r), FieldType::Real) => Value::Real(r),
            (ValueRef::Text(t), FieldType::Text | FieldType::Relation { .. } | FieldType::File(_) | FieldType::Yjs(_)) => {
                Value::Text(text(t)?.to_string())
            }
            (ValueRef::Text(t), FieldType::Enum(values)) => {
                let t = text(t)?;
                if !values.iter().any(|value| value == t) {
                    return Err(out_of_range());
                }
                Value::Text(t.to_string())
            }
            (ValueRef::Text(t), FieldType::Json) => stored_json(text(t)?).map_err(StoredValueError::Json)?,
            (other, expected) => return Err(StoredValueError::Mismatch { stored: other.data_type(), expected: expected.name() }),
        })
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
            Value::Json(_) | Value::StoredJson(_) => return Err(NotAScalar),
        })
    }
}

/// A row: field name to value. A stored row also has `_version`, the number of changes it has had.
pub type Row = BTreeMap<String, Value>;

/// The calling user, as the rules see it.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    /// The user's id, as the rules see it in `{"_user": "id"}`.
    pub id: UserId,
    /// The user's role, as the rules see it in `{"_user": "role"}`: a text.
    pub role: String,
    /// The values of the session, as the rules see them in `{"_session": "mfa"}` and `{"_session": "kind"}` (1c spec
    /// section 22a).
    pub session: SessionValues,
}

impl User {
    /// The user of server code that acts as a user (ruling R-b: `db.as(user)`, hooks, jobs): the session kind is
    /// `server` and `mfa` is false. No connection and no token has this kind.
    #[must_use]
    pub fn server(id: UserId, role: String) -> User {
        User { id, role, session: SessionValues::of(SessionKindValue::Server, false) }
    }
}

/// The kind of a session, as a rule sees it in `{"_session": "kind"}` (1c spec section 22a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKindValue {
    /// A session of a sign-in.
    User,
    /// An API token.
    ApiToken,
    /// A session of impersonation.
    Impersonation,
    /// A session that a package started for a user.
    Package,
    /// Server code that acts as a user (ruling R-b); never a connection.
    Server,
}

impl SessionKindValue {
    /// The text of the kind in a rule: `user`, `api_token`, `impersonation`, `package` or `server`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKindValue::User => "user",
            SessionKindValue::ApiToken => "api_token",
            SessionKindValue::Impersonation => "impersonation",
            SessionKindValue::Package => "package",
            SessionKindValue::Server => "server",
        }
    }

    /// The kinds that may read the audit log as a manager or as a superuser (design of the audit log, sections 10 and
    /// 12.6): a sign-in session, an impersonation session, and server code that acts as a user (`db.as(user)`, which names
    /// no session, so only the users row of the user counts). An API token never does, also when its user is a superuser
    /// or a manager. The read API (`PackageData::audit_log`) and the manager and superuser branches of `_auditTarget` (the
    /// read rule of `audit`, on the sync, find and read paths) use this one list.
    pub const AUDIT_READERS: [SessionKindValue; 3] = [SessionKindValue::User, SessionKindValue::Impersonation, SessionKindValue::Server];

    /// True when the kind is in [`SessionKindValue::AUDIT_READERS`].
    #[must_use]
    pub fn reads_audit(self) -> bool {
        SessionKindValue::AUDIT_READERS.contains(&self)
    }
}

/// The values of a session that a rule can read (1c spec section 22a). They are fixed for the life of a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionValues {
    /// The kind of the session.
    pub kind: SessionKindValue,
    /// True when the session proved a second factor. False for an API token, impersonation, a package session and
    /// server code.
    pub mfa: bool,
    /// The package that started the session: `Some` only for the kind `package`.
    pub package: Option<String>,
    /// The reason that the package gave when it started the session: `Some` only for the kind `package`.
    pub reason: Option<String>,
}

impl SessionValues {
    /// The values of a session of `kind` with `mfa`, and no package and no reason.
    #[must_use]
    pub fn of(kind: SessionKindValue, mfa: bool) -> SessionValues {
        SessionValues { kind, mfa, package: None, reason: None }
    }
}

/// A user of a test: the session of a sign-in with no second factor.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn test_user(id: impl Into<UserId>, role: &str) -> User {
    User { id: id.into(), role: role.to_string(), session: SessionValues::of(SessionKindValue::User, false) }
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
            Value::StoredJson(json) => ToSqlOutput::Borrowed(ValueRef::Text(json.text().as_bytes())),
        })
    }
}

/// The bytes of a value as a text column stores it; 0 for a value that is no text. A `json` value that cannot be
/// written is as large as can be, so that a size check refuses it.
pub(crate) fn text_bytes(value: &Value) -> usize {
    match value {
        Value::Text(text) => text.len(),
        Value::Json(json) => json_bytes(json),
        Value::StoredJson(stored) => stored.text().len(),
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Real(_) => 0,
    }
}

/// The bytes of the JSON text of `value`, with no copy of it; `usize::MAX` when it cannot be written.
fn json_bytes<T: Serialize + ?Sized>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_or(usize::MAX, |()| count.0)
}

#[cfg(test)]
mod tests {
    use rusqlite::types::ValueRef;

    use super::*;
    use crate::schema::FieldType;

    fn stored(field_type: &FieldType, value: ValueRef<'_>) -> Option<Value> {
        Value::from_stored(field_type, value).ok()
    }

    #[test]
    fn a_file_value_is_null_or_a_ulid() {
        let options = crate::schema::FileOptions { public: false, max_bytes: None, types: vec![], thumbs: vec![] };
        let field = Field {
            field_type: FieldType::File(options),
            required: false,
            default: None,
            read: None,
            write: None,
            derived: false,
            max_bytes: None,
        };
        let ulid = "01J00000000000000000000000";
        assert_eq!(value_problem(&field, &Value::Null), None);
        assert_eq!(value_problem(&field, &Value::Text(ulid.into())), None);
        let wanted = Some("must be a file id (a ULID of 26 characters)".to_string());
        for refused in
            ["", "x", "../../etc/passwd", "81J00000000000000000000000", "01J0000000000000000000000", "01J000000000000000000000000"]
        {
            assert_eq!(value_problem(&field, &Value::Text(refused.into())), wanted, "{refused:?}");
        }
        assert_eq!(value_problem(&field, &Value::Int(1)), wanted);
        assert_eq!(stored(&field.field_type, ValueRef::Text(ulid.as_bytes())), Some(Value::Text(ulid.into())));
    }

    #[test]
    fn a_stored_value_converts_by_its_field_type() {
        let enum_type = FieldType::Enum(vec!["a".into()]);
        assert_eq!(stored(&FieldType::Bool, ValueRef::Integer(1)), Some(Value::Bool(true)));
        assert_eq!(stored(&FieldType::Bool, ValueRef::Integer(0)), Some(Value::Bool(false)));
        assert_eq!(stored(&FieldType::Real, ValueRef::Integer(2)), Some(Value::Real(2.0)));
        assert_eq!(stored(&FieldType::Date, ValueRef::Integer(5)), Some(Value::Int(5)));
        assert_eq!(stored(&enum_type, ValueRef::Text(b"a")), Some(Value::Text("a".into())));
        assert_eq!(stored(&FieldType::Json, ValueRef::Text(b"[1]")), Some(Value::Json(serde_json::json!([1]))));
        assert_eq!(stored(&FieldType::Json, ValueRef::Null), Some(Value::Null));
    }

    #[test]
    fn a_stored_value_that_the_field_cannot_hold_does_not_convert() {
        let enum_type = FieldType::Enum(vec!["a".into()]);
        for (field_type, value) in [
            (&FieldType::Bool, ValueRef::Integer(2)),
            (&FieldType::Bool, ValueRef::Text(b"true")),
            (&FieldType::Int, ValueRef::Real(1.5)),
            (&FieldType::Text, ValueRef::Integer(1)),
            (&FieldType::Text, ValueRef::Blob(b"x")),
            (&FieldType::Text, ValueRef::Text(b"\xff")),
            (&FieldType::Json, ValueRef::Text(b"not json")),
            (&FieldType::Date, ValueRef::Integer(MAX_DATE + 1)),
            (&FieldType::Int, ValueRef::Integer(MAX_INT + 1)),
            (&FieldType::Int, ValueRef::Integer(-MAX_INT - 1)),
            (&enum_type, ValueRef::Text(b"b")),
        ] {
            assert!(Value::from_stored(field_type, value).is_err(), "{field_type:?} {value:?}");
        }
    }

    fn stored_json(text: &str) -> Value {
        Value::from_stored(&FieldType::Json, ValueRef::Text(text.as_bytes())).unwrap()
    }

    /// G123 with G118: only a json field reads as `StoredJson`. A stored text stays `Value::Text`, so `value_problem`
    /// still checks it against the `max_bytes` of its field.
    #[test]
    fn a_stored_text_is_checked_against_its_max_bytes() {
        let field = Field {
            field_type: FieldType::Text,
            required: false,
            default: None,
            read: None,
            write: None,
            derived: false,
            max_bytes: Some(3),
        };
        let fits = Value::from_stored(&FieldType::Text, ValueRef::Text(b"abc")).unwrap();
        let over = Value::from_stored(&FieldType::Text, ValueRef::Text(b"abcd")).unwrap();
        assert!(matches!(over, Value::Text(_)), "{over:?}");
        assert_eq!(value_problem(&field, &fits), None);
        assert_eq!(value_problem(&field, &over).as_deref(), Some("is 4 bytes of text; the most is 3"));
    }

    /// `[` and `]`, each `depth` times.
    fn nested(depth: usize) -> String {
        format!("{}{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn a_stored_json_text_stays_text() {
        let value = stored_json(r#"{"b":[1,2]}"#);
        let Value::StoredJson(json) = &value else { panic!("not stored json: {value:?}") };
        assert_eq!(json.text(), r#"{"b":[1,2]}"#);
        assert_eq!(serde_json::to_string(&value).unwrap(), r#"{"b":[1,2]}"#);
    }

    /// The scan accepts exactly what a parse accepts: a text 200 deep (above serde_json's recursion limit of 128) and a
    /// lone surrogate fail, although a scan with `IgnoredAny` passes both.
    #[test]
    fn a_stored_text_that_is_not_json_fails_as_before() {
        let deep = nested(200);
        for text in ["not json", deep.as_str(), r#""\ud800""#] {
            let result = Value::from_stored(&FieldType::Json, ValueRef::Text(text.as_bytes()));
            assert!(matches!(result, Err(StoredValueError::Json(_))), "{text}: {result:?}");
            assert!(serde_json::from_str::<serde_json::Value>(text).is_err(), "{text}");
        }
        for text in [deep.as_str(), r#""\ud800""#] {
            assert!(serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn stored_json_equals_the_parsed_value() {
        let spaced = stored_json(r#"{ "a" : 1 }"#);
        assert_eq!(spaced, Value::Json(serde_json::json!({"a": 1})));
        assert_eq!(Value::Json(serde_json::json!({"a": 1})), spaced);
        assert_ne!(stored_json("[1]"), Value::Json(serde_json::json!([2])));
        assert_eq!(stored_json(r#"{"a":1}"#), stored_json(r#"{ "a":1 }"#));
        assert_ne!(stored_json(r#"{"a":1}"#), stored_json(r#"{"a":2}"#));
        assert_ne!(stored_json("1"), Value::Int(1));
    }

    #[test]
    fn a_stored_json_is_no_rule_operand() {
        assert_eq!(Scalar::try_from(&stored_json("[1]")), Err(NotAScalar));
    }

    /// Ruling R1: a stored json value is not checked again for its depth and its numbers.
    #[test]
    fn a_deep_stored_json_fits_its_field() {
        let field =
            Field { field_type: FieldType::Json, required: false, default: None, read: None, write: None, derived: false, max_bytes: None };
        let deep = nested(70);
        assert_eq!(value_problem(&field, &stored_json(&deep)), None);
        let parsed: serde_json::Value = serde_json::from_str(&deep).unwrap();
        assert!(value_problem(&field, &Value::Json(parsed)).is_some());
    }

    #[test]
    fn a_stored_json_binds_its_text() {
        use rusqlite::{ToSql, types::ToSqlOutput};
        let value = stored_json(r#"{ "a" : 1 }"#);
        let bound = value.to_sql().unwrap();
        assert!(matches!(bound, ToSqlOutput::Borrowed(ValueRef::Text(text)) if text == br#"{ "a" : 1 }"#), "{bound:?}");
    }

    /// The JSON of a stored value is the JSON of its parsed value, as before the text was kept: compact, and with the
    /// text of each number.
    #[test]
    fn a_stored_json_serializes_as_its_parsed_value() {
        let text = r#"{ "a" : 1.50 }"#;
        let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
        let written = serde_json::to_string(&stored_json(text)).unwrap();
        assert_eq!(written, serde_json::to_string(&parsed).unwrap());
        assert_eq!(written, r#"{"a":1.50}"#);
    }

    /// A stored text with a token key of serde_json is refused, at each depth, at each place in its object and with an
    /// escape in the key: a parse would read such an object as other JSON. The twin: the token as a string value is text.
    #[test]
    fn a_stored_text_with_a_token_key_is_refused() {
        for text in [
            r#"{"$serde_json::private::Number":"1"}"#,
            r#"[{"$serde_json::private::Number":"1"}]"#,
            r#"{"a":1,"$serde_json::private::Number":"1"}"#,
            r#"{"$serde_json::private::Num\u0062er":"1"}"#,
            r#"{"$serde_json::private::RawValue":"[1]"}"#,
            r#"{"$serde_json::private::RawValue":5}"#,
        ] {
            let result = Value::from_stored(&FieldType::Json, ValueRef::Text(text.as_bytes()));
            assert!(matches!(result, Err(StoredValueError::Json(_))), "{text}: {result:?}");
        }
        let twin = stored_json(r#"["$serde_json::private::Number","$serde_json::private::RawValue"]"#);
        assert!(matches!(twin, Value::StoredJson(_)), "{twin:?}");
    }
}
