//! Aggregates of one collection (spec section 8): `count`, `sum`, `avg`, `min` and `max` over the rows
//! that a user may read, with a filter and at most [`MAX_GROUP_FIELDS`] group fields. A text group field
//! groups by bytes (`COLLATE BINARY`): "Foo" and "foo" are two groups, also on a `NOCASE` column.
//!
//! [`Collection::check_aggregate`] checks a request (spec section 8.2). It does not depend on the user:
//! a field with a read rule can never be a group field or a measure's field, so neither the refusal nor
//! a result can tell a hidden value. Server code with full authority may aggregate such a field
//! (`Collection::check_aggregate_for`), because no rule applies to it. `Database::query_aggregate` runs
//! the one statement of spec section 8.3 and converts the values by spec section 8.4.
use std::collections::BTreeMap;

use rusqlite::types::ValueRef;
use serde::{Deserialize, Serialize};

use crate::{
    authority::Authority,
    database::QueryError,
    rule::ROW_ALIAS,
    scalar::{MAX_INT, Scalar, Value},
    schema::{Collection, Field, FieldType},
};

/// The most group fields of an aggregate.
pub const MAX_GROUP_FIELDS: usize = 2;

/// The most measures of an aggregate.
pub const MAX_MEASURES: usize = 8;

/// The most groups of an aggregate; a larger result is refused with `QueryError::TooManyGroups`.
pub const MAX_GROUPS: usize = 1_000;

/// The largest answer of an aggregate (its snapshot, or the result of a re-run): the bytes of its groups as JSON.
/// A larger answer is refused with `QueryError::AggregateTooLarge` (the code `too_many_groups`). It bounds the
/// frame of an `aggSnapshot` and the group keys that a server keeps for a live aggregate: a group with the `max`
/// of a long text, for each row, can be large even under `MAX_GROUPS`.
pub const MAX_AGGREGATE_BYTES: usize = 1_048_576;

/// The longest name (`as`) of a measure, in bytes.
pub const MAX_MEASURE_NAME_BYTES: usize = 64;

/// The function of a measure. JSON form: `"count"`, `"sum"`, `"avg"`, `"min"`, `"max"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AggregateFn {
    /// The number of rows, or of rows where the field is not null.
    Count,
    /// The sum of the values that are not null.
    Sum,
    /// The mean of the values that are not null.
    Avg,
    /// The smallest value.
    Min,
    /// The largest value.
    Max,
}

impl AggregateFn {
    /// The name of the function in a request.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            AggregateFn::Count => "count",
            AggregateFn::Sum => "sum",
            AggregateFn::Avg => "avg",
            AggregateFn::Min => "min",
            AggregateFn::Max => "max",
        }
    }

    /// The SQL function. The one source of a function name in the SQL text.
    fn sql(self) -> &'static str {
        match self {
            AggregateFn::Count => "COUNT",
            AggregateFn::Sum => "SUM",
            AggregateFn::Avg => "AVG",
            AggregateFn::Min => "MIN",
            AggregateFn::Max => "MAX",
        }
    }
}

/// An optional key whose value, when the key is there, must be a `T`: `null` is refused as a `T` would
/// refuse it. With `#[serde(default)]`, a missing key is `None`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// One measure of an aggregate. JSON form: `{"fn": "sum", "field": "amount", "as": "total"}`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    /// The function.
    #[serde(rename = "fn")]
    pub function: AggregateFn,
    /// The field. `count` without a field counts rows; every other function needs one. An explicit
    /// `"field": null` is refused when it is parsed.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The name of the measure's value in each group.
    #[serde(rename = "as")]
    pub name: String,
}

/// An aggregate request of one collection, apart from its filter.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AggregateQuery {
    /// The group fields: 0 to [`MAX_GROUP_FIELDS`], distinct.
    pub group_by: Vec<String>,
    /// The measures: 1 to [`MAX_MEASURES`], with distinct names.
    pub measures: Vec<Measure>,
}

/// One group of an aggregate. JSON form: `{"key": [...], "values": {...}}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group {
    /// The value of each group field, in the order of `group_by`; null is a value. Empty with no `group_by`.
    pub key: Vec<Scalar>,
    /// The value of each measure, by its name.
    pub values: BTreeMap<String, Scalar>,
}

/// The result of an aggregate.
#[derive(Debug, Clone, PartialEq)]
pub struct AggregateSnapshot {
    /// The groups in key order: each group field in turn, null first, text by bytes, numbers by value,
    /// false before true. A text group field also groups by bytes: "Foo" and "foo" are two groups. With no
    /// `group_by`, exactly one group with the key `[]`.
    pub groups: Vec<Group>,
    /// The sequence number of the last commit that the groups include.
    pub seq: u64,
}

/// Why an aggregate request was refused. Its code is `invalid_aggregate`. A message names a field, a
/// function or a name, never a row value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AggregateError {
    /// The request has no measure.
    #[error("an aggregate needs at least one measure")]
    NoMeasures,
    /// The request has more than `limit` measures.
    #[error("an aggregate has at most {limit} measures")]
    TooManyMeasures {
        /// The most measures ([`MAX_MEASURES`]).
        limit: usize,
    },
    /// The request has more than `limit` group fields.
    #[error("an aggregate has at most {limit} group fields")]
    TooManyGroupFields {
        /// The most group fields ([`MAX_GROUP_FIELDS`]).
        limit: usize,
    },
    /// A group field or a measure names a field that the collection does not have.
    #[error("unknown field \"{field}\" in the aggregate")]
    UnknownField {
        /// The field.
        field: String,
    },
    /// A group field or a measure names a field that has a read rule, for any user.
    #[error("the field \"{field}\" has a read rule: it cannot be aggregated")]
    HiddenField {
        /// The field.
        field: String,
    },
    /// A group field or a measure names a `derived` field: no user reads it (spec 10.1).
    #[error("the field \"{field}\" is derived: no user reads it, so it cannot be aggregated")]
    DerivedField {
        /// The field.
        field: String,
    },
    /// A group field of a kind that cannot group rows (`real`, `json`).
    #[error("the field \"{field}\" is a {kind} field; it cannot group rows")]
    GroupKind {
        /// The field.
        field: String,
        /// The kind of the field.
        kind: &'static str,
    },
    /// A measure's field of a kind that its function does not take.
    #[error("the function \"{name}\" cannot take the {kind} field \"{field}\"", name = .function.name())]
    MeasureKind {
        /// The function.
        function: AggregateFn,
        /// The field.
        field: String,
        /// The kind of the field.
        kind: &'static str,
    },
    /// A function other than `count` without a field.
    #[error("the function \"{name}\" needs a field", name = .function.name())]
    FieldNeeded {
        /// The function.
        function: AggregateFn,
    },
    /// A measure's name does not match `^[a-z][A-Za-z0-9_]*$`, is longer than
    /// [`MAX_MEASURE_NAME_BYTES`], or is `key`.
    #[error("the measure name \"{name}\" is not valid: it must match ^[a-z][A-Za-z0-9_]*$, have at most 64 bytes and not be \"key\"")]
    BadName {
        /// The name.
        name: String,
    },
    /// Two measures have the same name, or a measure has the name of a group field.
    #[error("the name \"{name}\" is given twice in the aggregate")]
    DuplicateName {
        /// The name.
        name: String,
    },
    /// A group field is given twice.
    #[error("the field \"{field}\" is a group field twice")]
    DuplicateGroupField {
        /// The field.
        field: String,
    },
    /// A group field named `key`: a row of an aggregate has a `key` of its own (the text of its group values,
    /// the client's collection key), which a group field of that name would overwrite.
    #[error("the field \"key\" cannot group rows: a row of an aggregate has a key of its own")]
    KeyGroupField,
}

/// True for a kind whose values compare as text (`text`, `enum`, `relation`; `id` is `text`).
fn text_kind(field_type: &FieldType) -> bool {
    matches!(field_type, FieldType::Text | FieldType::Enum(_) | FieldType::Relation { .. } | FieldType::File(_) | FieldType::Yjs(_))
}

/// True when `name` is a valid measure name (spec section 8.2).
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= MAX_MEASURE_NAME_BYTES
        && name != "key"
        && chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Collection {
    /// The field `name` for an aggregate: known, not derived, and without a read rule unless `full` (full authority).
    fn aggregate_field(&self, name: &str, full: bool) -> Result<&Field, AggregateError> {
        match self.fields.get(name) {
            None => Err(AggregateError::UnknownField { field: name.to_string() }),
            Some(field) if field.read.is_some() && !full => Err(AggregateError::HiddenField { field: name.to_string() }),
            Some(field) if field.derived => Err(AggregateError::DerivedField { field: name.to_string() }),
            Some(field) => Ok(field),
        }
    }

    /// Checks an aggregate request (spec section 8.2): 1 to [`MAX_MEASURES`] measures; 0 to
    /// [`MAX_GROUP_FIELDS`] distinct group fields, each `id` or a field of kind text, enum, bool, int,
    /// date or relation; each measure's function with a field of a kind that it takes (`count`: any kind
    /// or none; `sum`, `avg`: int, real; `min`, `max`: every kind but json); no group field and no
    /// measure's field with a read rule or `derived`; each name valid and unique among the measures and the group
    /// fields. It does not depend on the user, so a refusal tells nothing of a row or of a rule's answer.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub fn check_aggregate(&self, query: &AggregateQuery) -> Result<(), AggregateError> {
        self.check_aggregate_with(query, false)
    }

    /// `check_aggregate` for `authority`: with a user, the same check; with full authority (server code), a group field
    /// or a measure's field may also have a field read rule, because no rule applies to full authority.
    ///
    /// # Errors
    ///
    /// The first problem found.
    pub(crate) fn check_aggregate_for(&self, query: &AggregateQuery, authority: &Authority) -> Result<(), AggregateError> {
        self.check_aggregate_with(query, matches!(authority, Authority::Full))
    }

    /// The check of `check_aggregate`; `full` lets a field with a read rule through.
    fn check_aggregate_with(&self, query: &AggregateQuery, full: bool) -> Result<(), AggregateError> {
        if query.measures.is_empty() {
            return Err(AggregateError::NoMeasures);
        }
        if query.measures.len() > MAX_MEASURES {
            return Err(AggregateError::TooManyMeasures { limit: MAX_MEASURES });
        }
        if query.group_by.len() > MAX_GROUP_FIELDS {
            return Err(AggregateError::TooManyGroupFields { limit: MAX_GROUP_FIELDS });
        }
        for (index, name) in query.group_by.iter().enumerate() {
            if query.group_by[..index].contains(name) {
                return Err(AggregateError::DuplicateGroupField { field: name.clone() });
            }
            if name == "key" {
                return Err(AggregateError::KeyGroupField);
            }
            let field = self.aggregate_field(name, full)?;
            if matches!(field.field_type, FieldType::Real | FieldType::Json) {
                return Err(AggregateError::GroupKind { field: name.clone(), kind: field.field_type.name() });
            }
        }
        for (index, measure) in query.measures.iter().enumerate() {
            match (&measure.field, measure.function) {
                (None, AggregateFn::Count) => {}
                (None, function) => return Err(AggregateError::FieldNeeded { function }),
                (Some(name), function) => {
                    let field = self.aggregate_field(name, full)?;
                    let takes = match function {
                        AggregateFn::Count => true,
                        AggregateFn::Sum | AggregateFn::Avg => matches!(field.field_type, FieldType::Int | FieldType::Real),
                        AggregateFn::Min | AggregateFn::Max => field.field_type != FieldType::Json,
                    };
                    if !takes {
                        return Err(AggregateError::MeasureKind { function, field: name.clone(), kind: field.field_type.name() });
                    }
                }
            }
            if !valid_name(&measure.name) {
                return Err(AggregateError::BadName { name: measure.name.clone() });
            }
            if query.group_by.contains(&measure.name) || query.measures[..index].iter().any(|earlier| earlier.name == measure.name) {
                return Err(AggregateError::DuplicateName { name: measure.name.clone() });
            }
        }
        Ok(())
    }

    /// `check_aggregate_for`, and the request in the form that the SQL of an aggregate takes
    /// (`CheckedAggregate`).
    pub(crate) fn checked_aggregate<'a>(
        &'a self,
        query: &'a AggregateQuery,
        authority: &Authority,
    ) -> Result<CheckedAggregate<'a>, AggregateError> {
        self.check_aggregate_for(query, authority)?;
        Ok(CheckedAggregate { collection: self, query })
    }
}

/// An aggregate request that `Collection::check_aggregate_for` accepted: the only form in which a request
/// reaches the SQL text (`CheckedAggregate::statement`). Each group field and each measure's field is a
/// field of the collection's validated schema, so its quoted name is safe in SQL text; each SQL function
/// comes from [`AggregateFn`]. Its column holds the real value: for a user, no such field has a read rule;
/// for full authority, a field may have one, and the source of `condition_in` is then the plain table, whose
/// column holds the stored value. Only `Collection::checked_aggregate` makes one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CheckedAggregate<'a> {
    collection: &'a Collection,
    query: &'a AggregateQuery,
}

/// The kind of the field `name` of a checked request; `check_aggregate` found the field.
fn kind<'a>(collection: &'a Collection, name: &str) -> Option<&'a FieldType> {
    collection.fields.get(name).map(|field| &field.field_type)
}

/// The column of a field over the source of a query.
fn column(name: &str) -> String {
    format!("{ROW_ALIAS}.\"{name}\"")
}

impl CheckedAggregate<'_> {
    /// The SQL of one measure (spec section 8.3).
    fn measure_sql(self, measure: &Measure) -> String {
        let function = measure.function.sql();
        let Some(name) = &measure.field else {
            return format!("{function}(*)");
        };
        let field = column(name);
        match (measure.function, kind(self.collection, name)) {
            // The exact integer sum, divided once; null when the count is 0 (a division by 0 is null).
            (AggregateFn::Avg, Some(FieldType::Int)) => {
                format!("CAST({}({field}) AS REAL) / {}({field})", AggregateFn::Sum.sql(), AggregateFn::Count.sql())
            }
            (AggregateFn::Min | AggregateFn::Max, Some(field_type)) if text_kind(field_type) => {
                format!("{function}({field} COLLATE BINARY)")
            }
            _ => format!("{function}({field})"),
        }
    }

    /// The statement of the aggregate over a query's source and condition (`Database::condition`: the
    /// read rule and the masked filter), with its last value, the `LIMIT`, bound after the condition's:
    ///
    /// ```sql
    /// SELECT <group columns>, <measures> FROM <source> WHERE <condition>
    /// [GROUP BY <each group column> [COLLATE BINARY]
    ///  ORDER BY <each group column> [COLLATE BINARY] ASC NULLS FIRST] LIMIT ?
    /// ```
    ///
    /// A text kind groups and orders with `COLLATE BINARY`: a column of another collation (`NOCASE`) would join
    /// "a" and "A" into one group with either key, as a comparison of a filter never does. So "Foo" and "foo" are
    /// two groups. With no group field there is no `GROUP BY`, and SQLite gives exactly one row.
    pub(crate) fn statement(self, source: &str, condition: &str) -> String {
        let groups: Vec<String> = self.query.group_by.iter().map(|name| column(name)).collect();
        let mut select = groups;
        select.extend(self.query.measures.iter().map(|measure| self.measure_sql(measure)));
        let mut text = format!("SELECT {} FROM {source} WHERE {condition}", select.join(", "));
        if !self.query.group_by.is_empty() {
            let keys: Vec<String> = self
                .query
                .group_by
                .iter()
                .map(|name| {
                    let collate = if kind(self.collection, name).is_some_and(text_kind) { " COLLATE BINARY" } else { "" };
                    format!("{}{collate}", column(name))
                })
                .collect();
            let order: Vec<String> = keys.iter().map(|key| format!("{key} ASC NULLS FIRST")).collect();
            text.push_str(&format!(" GROUP BY {} ORDER BY {}", keys.join(", "), order.join(", ")));
        }
        text.push_str(" LIMIT ?");
        text
    }

    /// The measure that SQLite's "integer overflow" is given to: the first `sum` or `avg` of an int
    /// field (only `SUM` raises it, also inside the int `avg`). SQLite does not say which `SUM` overflowed.
    pub(crate) fn int_sum_measure(self) -> Option<String> {
        self.query
            .measures
            .iter()
            .find(|measure| {
                matches!(measure.function, AggregateFn::Sum | AggregateFn::Avg)
                    && measure.field.as_deref().and_then(|name| kind(self.collection, name)) == Some(&FieldType::Int)
            })
            .map(|measure| measure.name.clone())
    }

    /// One row of the statement as a group, and the name of the first measure whose int sum is outside
    /// ±[`MAX_INT`] (its value is then null in the group).
    ///
    /// # Errors
    ///
    /// A value of a type that the column cannot give (a storage error).
    pub(crate) fn group(self, raw: &rusqlite::Row<'_>) -> Result<(Group, Option<String>), QueryError> {
        let mut key = Vec::with_capacity(self.query.group_by.len());
        for (index, name) in self.query.group_by.iter().enumerate() {
            let field_type = kind(self.collection, name).ok_or_else(|| storage(format!("no field \"{name}\"")))?;
            key.push(stored_scalar(field_type, raw.get_ref(index).map_err(storage)?).map_err(storage)?);
        }
        let mut values = BTreeMap::new();
        let mut overflow = None;
        for (offset, measure) in self.query.measures.iter().enumerate() {
            let stored = raw.get_ref(self.query.group_by.len() + offset).map_err(storage)?;
            let field_type = measure.field.as_deref().and_then(|name| kind(self.collection, name));
            let value = match (measure.function, field_type, stored) {
                (_, _, ValueRef::Null) => Scalar::Null,
                (AggregateFn::Count, _, ValueRef::Integer(count)) => Scalar::Int(count),
                (AggregateFn::Sum, Some(FieldType::Int), ValueRef::Integer(sum)) => {
                    if (-MAX_INT..=MAX_INT).contains(&sum) {
                        Scalar::Int(sum)
                    } else {
                        overflow.get_or_insert_with(|| measure.name.clone());
                        Scalar::Null
                    }
                }
                (AggregateFn::Sum | AggregateFn::Avg, _, ValueRef::Real(real)) => Scalar::Real(real),
                // SQLite keeps the first of two equal values, so a zero is made `0.0`: its sign does not
                // depend on the scan order. (A REAL column stores no `-0.0` today: `sqlite_facts.rs`.)
                (AggregateFn::Min | AggregateFn::Max, Some(field_type), stored) => {
                    match stored_scalar(field_type, stored).map_err(storage)? {
                        Scalar::Real(0.0) => Scalar::Real(0.0),
                        value => value,
                    }
                }
                (function, _, stored) => {
                    return Err(storage(format!(
                        "the {} measure \"{}\" gave a {} value",
                        function.name(),
                        measure.name,
                        stored.data_type()
                    )));
                }
            };
            values.insert(measure.name.clone(), value);
        }
        Ok((Group { key, values }, overflow))
    }
}

/// A storage error with the cause as text.
fn storage(error: impl std::fmt::Display) -> QueryError {
    QueryError::Storage(error.to_string())
}

/// A stored value of a field of this kind as a scalar: a bool from 0 and 1, a real from an integer.
fn stored_scalar(field_type: &FieldType, stored: ValueRef<'_>) -> Result<Scalar, String> {
    let value = Value::from_stored(field_type, stored).map_err(|e| e.to_string())?;
    Scalar::try_from(&value).map_err(|e| e.to_string())
}

/// The bytes of `group` as JSON, when they fit in `budget`; `None` when they do not. It counts as it serializes
/// and stops at the budget, so a large group never becomes a large string.
#[must_use]
pub fn group_bytes(group: &Group, budget: usize) -> Option<usize> {
    json_bytes(group, budget)
}

/// The bytes of `value` as JSON, when they fit in `budget`; `None` when they do not. It counts as it
/// serializes and stops at the budget, so a large value never becomes a large string.
pub(crate) fn json_bytes(value: &impl serde::Serialize, budget: usize) -> Option<usize> {
    struct Count {
        bytes: usize,
        budget: usize,
    }
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.bytes = self.bytes.saturating_add(bytes.len());
            if self.bytes > self.budget {
                return Err(std::io::Error::other("over the budget"));
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count { bytes: 0, budget };
    serde_json::to_writer(&mut count, value).ok().map(|()| count.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        expr::Expr,
        names::{CollectionName, PackageName},
        schema::Schema,
    };

    const SCHEMA: &str = r#"{
        "formatVersion": 7,
        "collections": {
            "things": {
                "fields": {
                    "t": { "type": "text", "required": false },
                    "n": { "type": "int", "required": false },
                    "r": { "type": "real", "required": false },
                    "b": { "type": "bool", "required": false },
                    "owner": { "type": "text", "required": true },
                    "h": { "type": "int", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
                },
                "indexes": [],
                "rules": { "read": {} }
            }
        }
    }"#;

    fn things() -> Collection {
        let schema = Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
        schema.collections[&CollectionName::parse("demo/things").unwrap()].clone()
    }

    fn measure(function: AggregateFn, field: Option<&str>, name: &str) -> Measure {
        Measure { function, field: field.map(str::to_string), name: name.into() }
    }

    fn every_measure() -> Vec<Measure> {
        vec![
            measure(AggregateFn::Count, None, "rows"),
            measure(AggregateFn::Count, Some("t"), "texts"),
            measure(AggregateFn::Sum, Some("n"), "sumN"),
            measure(AggregateFn::Avg, Some("n"), "avgN"),
            measure(AggregateFn::Avg, Some("r"), "avgR"),
            measure(AggregateFn::Min, Some("t"), "minT"),
            measure(AggregateFn::Max, Some("t"), "maxT"),
            measure(AggregateFn::Max, Some("b"), "maxB"),
        ]
    }

    #[test]
    fn the_statement_without_groups_has_no_group_by() {
        let collection = things();
        let query = AggregateQuery { group_by: vec![], measures: every_measure() };
        let checked = collection.checked_aggregate(&query, &Authority::Full).unwrap();
        assert_eq!(
            checked.statement("\"demo_things\" AS r", "(1) AND (1)"),
            "SELECT COUNT(*), COUNT(r.\"t\"), SUM(r.\"n\"), CAST(SUM(r.\"n\") AS REAL) / COUNT(r.\"n\"), AVG(r.\"r\"), \
             MIN(r.\"t\" COLLATE BINARY), MAX(r.\"t\" COLLATE BINARY), MAX(r.\"b\") FROM \"demo_things\" AS r WHERE (1) AND (1) LIMIT ?"
        );
    }

    #[test]
    fn the_statement_with_groups_orders_text_by_bytes_and_null_first() {
        let collection = things();
        let query = AggregateQuery { group_by: vec!["t".into(), "n".into()], measures: vec![measure(AggregateFn::Count, None, "rows")] };
        let checked = collection.checked_aggregate(&query, &Authority::Full).unwrap();
        assert_eq!(
            checked.statement("\"demo_things\" AS r", "(1) AND (1)"),
            "SELECT r.\"t\", r.\"n\", COUNT(*) FROM \"demo_things\" AS r WHERE (1) AND (1) \
             GROUP BY r.\"t\" COLLATE BINARY, r.\"n\" ORDER BY r.\"t\" COLLATE BINARY ASC NULLS FIRST, r.\"n\" ASC NULLS FIRST LIMIT ?"
        );
    }

    #[test]
    fn a_filter_on_a_hidden_field_reads_the_masked_column_of_the_source() {
        let collection = things();
        let filter: Expr = serde_json::from_str(r#"{"h": {"_eq": 5}}"#).unwrap();
        let user = crate::scalar::test_user(crate::test_id("alice"), "member");
        let sql = collection.filter_sql("demo_things", &filter, &user);
        let query = AggregateQuery { group_by: vec!["t".into()], measures: vec![measure(AggregateFn::Sum, Some("n"), "sumN")] };
        let checked = collection.checked_aggregate(&query, &Authority::User(user.clone())).unwrap();
        let condition = format!("(1) AND ({})", sql.condition);
        let statement = checked.statement(&sql.source, &condition);
        // The source is the derived table with the masked column; the filter reads only that column.
        assert!(sql.source.starts_with("(SELECT m.*, (CASE WHEN "), "{}", sql.source);
        assert!(sql.source.ends_with(" THEN m.\"h\" ELSE NULL END) AS \"__m_h\" FROM \"demo_things\" AS m) AS r"), "{}", sql.source);
        assert!(sql.condition.contains("r.\"__m_h\"") && !sql.condition.contains("r.\"h\""), "{}", sql.condition);
        assert_eq!(
            statement,
            format!(
                "SELECT r.\"t\", SUM(r.\"n\") FROM {} WHERE {condition} GROUP BY r.\"t\" COLLATE BINARY ORDER BY r.\"t\" COLLATE BINARY ASC NULLS FIRST LIMIT ?",
                sql.source
            )
        );
    }

    #[test]
    fn the_overflow_of_sqlite_goes_to_the_first_int_sum_or_avg() {
        let collection = things();
        let query = AggregateQuery {
            group_by: vec![],
            measures: vec![
                measure(AggregateFn::Sum, Some("r"), "sumR"),
                measure(AggregateFn::Avg, Some("n"), "avgN"),
                measure(AggregateFn::Sum, Some("n"), "sumN"),
            ],
        };
        assert_eq!(collection.checked_aggregate(&query, &Authority::Full).unwrap().int_sum_measure().as_deref(), Some("avgN"));
        let none = AggregateQuery { group_by: vec![], measures: vec![measure(AggregateFn::Count, None, "rows")] };
        assert_eq!(collection.checked_aggregate(&none, &Authority::Full).unwrap().int_sum_measure(), None);
    }
}
