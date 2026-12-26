//! An independent model of the values after a migration, written from the documented rules of the
//! generator (module documentation of `src/generate.rs`) and from SQLite's documented `CAST`
//! semantics, never from the generator's own copy expressions.
//!
//! For each row and each field of the target schema: a field that maps to a field of the source
//! (same name in the paired table, or renamed by a decision) keeps its value when the kind is the
//! same, and gets `cast(value, from, to)` when it changes; a new field gets its default, the backfill,
//! or null; a null in a field that becomes `NOT NULL` gets the default, else the backfill; an enum
//! value that the target enum does not have gets the backfill.
//!
//! Cells of the cast matrix that the model gives exactly, and the ones it gives by storage type only,
//! are listed on [`cast`].
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Field, FieldType, MAX_DATE, MAX_INT, Schema, Value};
use rusqlite::types::Value as Sql;

use super::rows::{KeyPart, Rows, same_key, unique_key};

/// The kind of a field as the shape shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Text.
    Text,
    /// Int.
    Int,
    /// Date: an integer with another range.
    Date,
    /// Real.
    Real,
    /// Bool.
    Bool,
    /// Enum with its values.
    Enum(Vec<String>),
    /// Json.
    Json,
    /// Relation.
    Relation,
}

impl Kind {
    /// The kind of a field.
    pub fn of(field: &Field) -> Kind {
        match &field.field_type {
            FieldType::Text => Kind::Text,
            FieldType::Int => Kind::Int,
            FieldType::Date => Kind::Date,
            FieldType::Real => Kind::Real,
            FieldType::Bool => Kind::Bool,
            FieldType::Enum(values) => Kind::Enum(values.clone()),
            FieldType::Json => Kind::Json,
            FieldType::Relation { .. } => Kind::Relation,
            FieldType::File(_) | FieldType::Yjs(_) => unreachable!("the property tests make no file or yjs field"),
        }
    }

    /// The name of the kind.
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Int => "int",
            Kind::Date => "date",
            Kind::Real => "real",
            Kind::Bool => "bool",
            Kind::Enum(_) => "enum",
            Kind::Json => "json",
            Kind::Relation => "relation",
        }
    }

    /// Text, enum or relation: text that is not json.
    fn text_like(&self) -> bool {
        matches!(self, Kind::Text | Kind::Enum(_) | Kind::Relation)
    }

    /// The same kind, ignoring enum values.
    pub fn same(&self, other: &Kind) -> bool {
        self.name() == other.name()
    }
}

/// The expected value of a cell.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// Exactly this stored value.
    Exact(Sql),
    /// Text that parses as this JSON value.
    Json(serde_json::Value),
    /// An integer (value not modelled).
    AnyInt,
    /// An integer 0 or 1 (value not modelled).
    AnyBool,
    /// A real (value not modelled).
    AnyReal,
    /// Text (value not modelled).
    AnyText,
}

impl Cell {
    /// True when the stored value matches.
    pub fn matches(&self, actual: &Sql) -> bool {
        match (self, actual) {
            (Cell::Exact(Sql::Real(x)), Sql::Real(y)) => x.to_bits() == y.to_bits() || x == y,
            (Cell::Exact(expected), actual) => expected == actual,
            (Cell::Json(expected), Sql::Text(text)) => serde_json::from_str::<serde_json::Value>(text).is_ok_and(|v| json_eq(&v, expected)),
            (Cell::AnyInt, Sql::Integer(_)) | (Cell::AnyReal, Sql::Real(_)) | (Cell::AnyText, Sql::Text(_)) => true,
            (Cell::AnyBool, Sql::Integer(i)) => *i == 0 || *i == 1,
            _ => false,
        }
    }

    fn is_null(&self) -> bool {
        *self == Cell::Exact(Sql::Null)
    }

    /// The exact value, if the model knows it.
    pub fn exact(&self) -> Option<Sql> {
        match self {
            Cell::Exact(v) => Some(v.clone()),
            _ => None,
        }
    }
}

/// Equal JSON values; numbers compare by their value, not by their text.
fn json_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value as J;
    match (a, b) {
        (J::Number(x), J::Number(y)) => x.as_f64() == y.as_f64(),
        (J::Array(x), J::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| json_eq(x, y)),
        (J::Object(x), J::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w))),
        _ => a == b,
    }
}

/// The SQLite storage of a schema value (a default or a backfill) in a field of this type.
pub fn value_cell(field_type: &FieldType, value: &Value) -> Cell {
    match (field_type, value) {
        (FieldType::Json, Value::Json(json)) => Cell::Json(json.clone()),
        (FieldType::Json, other) => Cell::Json(other.to_json()),
        (_, Value::Null) => Cell::Exact(Sql::Null),
        (_, Value::Bool(b)) => Cell::Exact(Sql::Integer(i64::from(*b))),
        (FieldType::Real, Value::Int(i)) => Cell::Exact(Sql::Real(int_to_real(*i))),
        (_, Value::Int(i)) => Cell::Exact(Sql::Integer(*i)),
        (_, Value::Real(r)) => Cell::Exact(Sql::Real(*r)),
        (_, Value::Text(t)) => Cell::Exact(Sql::Text(t.clone())),
        (_, Value::Json(j)) => Cell::Exact(Sql::Text(j.to_string())),
        (_, Value::StoredJson(j)) => Cell::Exact(Sql::Text(j.text().to_string())),
    }
}

trait ToJson {
    fn to_json(&self) -> serde_json::Value;
}

impl ToJson for Value {
    fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => (*b).into(),
            Value::Int(i) => (*i).into(),
            Value::Real(r) => serde_json::Number::from_f64(*r).map_or(serde_json::Value::Null, serde_json::Value::Number),
            Value::Text(t) => t.clone().into(),
            Value::Json(j) => j.clone(),
            Value::StoredJson(j) => j.value().expect("a stored json text parses"),
        }
    }
}

/// `(double)i`, as C and SQLite convert: round to nearest, ties to even (Rust's parse does the same).
pub fn int_to_real(i: i64) -> f64 {
    i.to_string().parse().expect("f64")
}

/// SQLite's `CAST(real AS INTEGER)`: truncation toward zero, saturating at the limits of i64.
pub fn real_to_int(r: f64) -> i64 {
    if r >= 9_223_372_036_854_775_807.0 {
        i64::MAX
    } else if r <= -9_223_372_036_854_775_808.0 {
        i64::MIN
    } else {
        format!("{:.0}", r.trunc()).parse().expect("integral")
    }
}

fn skip_space(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r'])
}

/// SQLite's `CAST(text AS INTEGER)`: the longest prefix (after leading spaces) that is an integer,
/// else 0. `None` when the prefix has more than 18 digits (the clamping is not modelled).
pub fn text_to_int(text: &str) -> Option<i64> {
    let rest = skip_space(text);
    let (negative, rest) = match rest.as_bytes().first() {
        Some(b'-') => (true, &rest[1..]),
        Some(b'+') => (false, &rest[1..]),
        _ => (false, rest),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let digits = digits.trim_start_matches('0');
    if digits.len() > 18 {
        return None;
    }
    let value: i64 = if digits.is_empty() { 0 } else { digits.parse().ok()? };
    Some(if negative { -value } else { value })
}

/// SQLite's `CAST(text AS REAL)`: the longest prefix (after leading spaces) that is a real, else 0.
/// `None` when the prefix has more than 15 significant digits or an exponent beyond 50 either way
/// (SQLite's conversion is not correctly rounded there: `src/sql.rs`).
pub fn text_to_real(text: &str) -> Option<f64> {
    let rest = skip_space(text);
    let bytes = rest.as_bytes();
    let mut end = 0;
    if matches!(bytes.first(), Some(b'-' | b'+')) {
        end = 1;
    }
    let digits_start = end;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    let mut mantissa_digits = end - digits_start;
    if bytes.get(end) == Some(&b'.') {
        let mut after = end + 1;
        while bytes.get(after).is_some_and(u8::is_ascii_digit) {
            after += 1;
        }
        mantissa_digits += after - end - 1;
        if after > end + 1 || mantissa_digits > 0 {
            end = after;
        }
    }
    if mantissa_digits == 0 {
        return Some(0.0);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut at = end + 1;
        if matches!(bytes.get(at), Some(b'-' | b'+')) {
            at += 1;
        }
        let exp_start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if at > exp_start {
            let exponent: i64 = rest[exp_start..at].parse().ok()?;
            if exponent.abs() > 50 {
                return None;
            }
            end = at;
        }
    }
    let significant = rest[..end].chars().take_while(|c| !matches!(c, 'e' | 'E')).filter(char::is_ascii_digit).count();
    if significant > 15 {
        return None;
    }
    rest[..end].parse().ok()
}

/// SQLite's text of a real (`printf("%!.15g")`): 15 significant digits, trailing zeros removed, at
/// least one digit after the point, exponent form below 1e-4 and from 1e15, with at least two
/// exponent digits.
pub fn real_text(r: f64) -> Option<String> {
    if !r.is_finite() {
        return None;
    }
    if r == 0.0 {
        return Some("0.0".into());
    }
    let formatted = format!("{:.14e}", r.abs());
    let (mantissa, exponent) = formatted.split_once('e')?;
    let exponent: i32 = exponent.parse().ok()?;
    let digits: String = mantissa.replace('.', "");
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let sign = if r < 0.0 { "-" } else { "" };
    if !(-4..15).contains(&exponent) {
        let (head, tail) = digits.split_at(1);
        let tail = if tail.is_empty() { "0" } else { tail };
        let exp_sign = if exponent < 0 { '-' } else { '+' };
        return Some(format!("{sign}{head}.{tail}e{exp_sign}{:02}", exponent.abs()));
    }
    let point = exponent + 1;
    let text = if point <= 0 {
        format!("0.{}{digits}", "0".repeat(usize::try_from(-point).ok()?))
    } else {
        let point = usize::try_from(point).ok()?;
        if digits.len() <= point {
            format!("{digits}{}.0", "0".repeat(point - digits.len()))
        } else {
            format!("{}.{}", &digits[..point], &digits[point..])
        }
    };
    Some(format!("{sign}{text}"))
}

fn text_value(v: &Sql) -> String {
    match v {
        Sql::Text(t) => t.clone(),
        other => panic!("a text-like kind holds {other:?}"),
    }
}

/// The value of `CAST`/conversion of a non-null stored value from one kind to another.
///
/// Exact cells: text-like to text-like (copy), int, date or bool to anything, real to int, date and bool,
/// real to text, json, relation and enum (the `%!.15g` text of SQLite), text, enum and relation to
/// json (`json_quote`, compared as a JSON string), text-like to int, real and bool when the numeric
/// prefix is short (at most 18 digits for an int, 15 significant digits and an exponent within 50 for
/// a real). Only by storage type: text-like to int, real and bool with a longer prefix.
pub fn cast(v: &Sql, from: &Kind, to: &Kind) -> Cell {
    use Kind as K;
    let exact = Cell::Exact;
    match (from, to) {
        (K::Int | K::Date | K::Bool, K::Int | K::Date) => exact(v.clone()),
        (K::Int | K::Date | K::Bool, K::Real) => exact(Sql::Real(int_to_real(int(v)))),
        (K::Int | K::Date | K::Bool, K::Bool) => exact(Sql::Integer(i64::from(int(v) != 0))),
        (K::Int | K::Date | K::Bool, _) => exact(Sql::Text(int(v).to_string())),
        (K::Real, K::Int | K::Date) => exact(Sql::Integer(real_to_int(real(v)))),
        (K::Real, K::Real) => exact(v.clone()),
        (K::Real, K::Bool) => exact(Sql::Integer(i64::from(real(v) != 0.0))),
        (K::Real, _) => real_text(real(v)).map_or(Cell::AnyText, |t| exact(Sql::Text(t))),
        (_, K::Int | K::Date) => text_to_int(&text_value(v)).map_or(Cell::AnyInt, |i| exact(Sql::Integer(i))),
        (_, K::Real) => text_to_real(&text_value(v)).map_or(Cell::AnyReal, |r| exact(Sql::Real(r))),
        (_, K::Bool) => text_to_real(&text_value(v)).map_or(Cell::AnyBool, |r| exact(Sql::Integer(i64::from(r != 0.0)))),
        (K::Text | K::Enum(_) | K::Relation, K::Json) => Cell::Json(serde_json::Value::String(text_value(v))),
        _ => exact(v.clone()),
    }
}

fn int(v: &Sql) -> i64 {
    match v {
        Sql::Integer(i) => *i,
        other => panic!("not an integer: {other:?}"),
    }
}

fn real(v: &Sql) -> f64 {
    match v {
        Sql::Real(r) => *r,
        other => panic!("not a real: {other:?}"),
    }
}

/// Which table and column of the source each table and column of the target comes from.
#[derive(Debug, Clone, Default)]
pub struct Mapping {
    /// Target table to source table.
    pub tables: BTreeMap<String, String>,
    /// (Target table, target column) to source column, for renamed columns.
    pub columns: BTreeMap<(String, String), String>,
}

impl Mapping {
    /// The mapping of the other direction.
    pub fn reversed(&self) -> Mapping {
        Mapping {
            tables: self.tables.iter().map(|(to, from)| (from.clone(), to.clone())).collect(),
            columns: self
                .columns
                .iter()
                .map(|((to_t, to_c), from_c)| ((self.tables[to_t].clone(), from_c.clone()), to_c.clone()))
                .collect(),
        }
    }

    /// The source column of a target column, if the source table has it.
    pub fn source_column(&self, from: &Schema, to_table: &str, to_column: &str) -> Option<(String, String)> {
        let from_table = self.tables.get(to_table)?;
        let collection = from.collections.iter().find(|(n, _)| n.table() == *from_table)?.1;
        let column = self.columns.get(&(to_table.to_string(), to_column.to_string())).cloned().unwrap_or_else(|| to_column.to_string());
        collection.fields.contains_key(&column).then(|| (from_table.clone(), column))
    }
}

/// The expected rows after a migration.
#[derive(Debug, Default)]
pub struct Expected {
    /// The rows of each target table: id and the cells by column.
    pub tables: BTreeMap<String, Vec<BTreeMap<String, Cell>>>,
    /// The target columns (`table.column`) that need a value that no default or backfill gives.
    pub needs: BTreeSet<String>,
    /// The cast cells used, `from->to`.
    pub casts: Vec<String>,
}

/// The value that a target column gets for a row that needs one (a backfill, or the old default for
/// a down), by target table and column.
pub type Fill<'a> = &'a dyn Fn(&str, &str) -> Option<Cell>;

/// The model: the rows of `to` after the migration from `from` with `rows`. `down` is true for the
/// derived down of a migration, whose conversions between json and text, enum or relation invert
/// the up's: json to text-like gives the text of a JSON string (another JSON value keeps its text),
/// and text-like to json keeps valid JSON text (other text becomes a JSON string).
pub fn migrate(from: &Schema, rows: &Rows, to: &Schema, mapping: &Mapping, fill: Fill<'_>, down: bool) -> Expected {
    let mut expected = Expected::default();
    for (name, collection) in &to.collections {
        let table = name.table();
        let source_rows = mapping.tables.get(&table).and_then(|t| rows.get(t)).cloned().unwrap_or_default();
        // A new table has no rows; a table with a source needs values by its fields.
        let paired = mapping.tables.get(&table).is_some_and(|t| from.collections.keys().any(|n| n.table() == *t));
        for (field_name, field) in collection.fields.iter().filter(|(n, _)| paired && *n != "id") {
            if structural_need(from, to_field_source(mapping, from, &table, field_name), field, fill(&table, field_name).is_some()) {
                expected.needs.insert(format!("{table}.{field_name}"));
            }
        }
        let mut out = Vec::new();
        for row in &source_rows {
            let mut cells = BTreeMap::new();
            cells.insert("id".to_string(), Cell::Exact(row["id"].clone()));
            cells.insert("_version".to_string(), Cell::Exact(row["_version"].clone()));
            cells.insert("_seq".to_string(), Cell::Exact(row["_seq"].clone()));
            // A table with search has `_doc`: the copy keeps the source row's key, and SQLite assigns
            // one when the source table has none (`one_case` checks that the keys are distinct).
            if collection.search.is_some() {
                cells.insert("_doc".to_string(), row.get("_doc").map_or(Cell::AnyInt, |doc| Cell::Exact(doc.clone())));
            }
            for (field_name, field) in collection.fields.iter().filter(|(n, _)| *n != "id") {
                let key = format!("{table}.{field_name}");
                let mut needs = false;
                let mut given = |needs: &mut bool| {
                    fill(&table, field_name).unwrap_or_else(|| {
                        *needs = true;
                        Cell::Exact(Sql::Null)
                    })
                };
                let null_fill = |needs: &mut bool, given: &mut dyn FnMut(&mut bool) -> Cell| match &field.default {
                    Some(default) => value_cell(&field.field_type, default),
                    None => given(needs),
                };
                let cell = match mapping.source_column(from, &table, field_name) {
                    None => {
                        if field.default.is_some() || !field.nullable() {
                            null_fill(&mut needs, &mut given)
                        } else {
                            Cell::Exact(Sql::Null)
                        }
                    }
                    Some((from_table, from_column)) => {
                        let from_field =
                            &from.collections.iter().find(|(n, _)| n.table() == from_table).expect("source").1.fields[&from_column];
                        let (from_kind, to_kind) = (Kind::of(from_field), Kind::of(field));
                        let old = row.get(&from_column).cloned().unwrap_or(Sql::Null);
                        let mut cell = if old == Sql::Null {
                            Cell::Exact(Sql::Null)
                        } else if from_kind.same(&to_kind) {
                            Cell::Exact(old.clone())
                        } else if down && from_kind == Kind::Json && to_kind.text_like() {
                            match serde_json::from_str(&text_value(&old)).expect("json") {
                                serde_json::Value::String(s) => Cell::Exact(Sql::Text(s)),
                                _ => Cell::Exact(old.clone()),
                            }
                        } else if down && from_kind.text_like() && to_kind == Kind::Json {
                            match serde_json::from_str::<serde_json::Value>(&text_value(&old)) {
                                Ok(_) => Cell::Exact(old.clone()),
                                Err(_) => Cell::Json(serde_json::Value::String(text_value(&old))),
                            }
                        } else {
                            cast(&old, &from_kind, &to_kind)
                        };
                        if !from_kind.same(&to_kind) {
                            expected.casts.push(format!("{}->{}", from_kind.name(), to_kind.name()));
                        }
                        let fits = matches!((&from_kind, &to_kind), (Kind::Enum(old_values), Kind::Enum(values)) if old_values.iter().all(|v| values.contains(v)));
                        if let Kind::Enum(values) = &to_kind
                            && !fits
                            && !cell.is_null()
                        {
                            match &cell {
                                Cell::Exact(Sql::Text(t)) if values.contains(t) => {}
                                Cell::Exact(_) => cell = given(&mut needs),
                                _ => cell = Cell::AnyText,
                            }
                        }
                        if cell.is_null() && !field.nullable() { null_fill(&mut needs, &mut given) } else { cell }
                    }
                };
                if needs && !expected.needs.contains(&key) {
                    panic!("the model needs a value for {key} that the structural check does not see");
                }
                cells.insert(field_name.clone(), cell);
            }
            out.push(cells);
        }
        expected.tables.insert(table, out);
    }
    expected
}

fn to_field_source<'s>(mapping: &Mapping, from: &'s Schema, table: &str, field: &str) -> Option<&'s Field> {
    let (from_table, from_column) = mapping.source_column(from, table, field)?;
    from.collections.iter().find(|(n, _)| n.table() == from_table).map(|(_, c)| &c.fields[&from_column])
}

/// True when some row may need a value for the target field that no default gives and no fill is
/// `given`: a new field that cannot hold null; a field that becomes an enum, or an enum that loses
/// values; a field that becomes `NOT NULL` with no default. This is decided by the fields, not by the
/// rows, as the generator decides it.
fn structural_need(_from: &Schema, source: Option<&Field>, field: &Field, given: bool) -> bool {
    if given {
        return false;
    }
    let Some(source) = source else { return !field.nullable() && field.default.is_none() };
    let (from_kind, to_kind) = (Kind::of(source), Kind::of(field));
    if let Kind::Enum(values) = &to_kind {
        let fits = matches!(&from_kind, Kind::Enum(old) if old.iter().all(|v| values.contains(v)));
        if !fits {
            return true;
        }
    }
    !field.nullable() && source.nullable() && field.default.is_none()
}

/// What the model says about a migration's constraints: `Some(true)` it fails, `Some(false)` it
/// passes, `None` the model does not know (a value that it gives by type only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Prediction {
    /// A relation points to no row.
    pub foreign_key: Option<bool>,
    /// A unique index has two equal keys.
    pub unique: Option<bool>,
    /// A value breaks a `CHECK` (enum, bool, json, the range of an int or a date).
    pub check: Option<bool>,
}

fn tri_or(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// The prediction for the expected rows of `to`.
pub fn predict(to: &Schema, expected: &Expected) -> Prediction {
    let mut prediction = Prediction { foreign_key: Some(false), unique: Some(false), check: Some(false) };
    let ids: BTreeMap<String, BTreeSet<String>> = expected
        .tables
        .iter()
        .map(|(t, rows)| (t.clone(), rows.iter().filter_map(|r| r["id"].exact()).map(|v| text_value(&v)).collect()))
        .collect();
    for (name, collection) in &to.collections {
        let rows = &expected.tables[&name.table()];
        for (field_name, field) in &collection.fields {
            for row in rows {
                let cell = &row[field_name];
                match (&field.field_type, cell) {
                    (_, Cell::Exact(Sql::Null)) => {}
                    (FieldType::Relation { target, .. }, Cell::Exact(Sql::Text(t))) => {
                        prediction.foreign_key = tri_or(prediction.foreign_key, Some(!ids[&target.table()].contains(t)));
                    }
                    (FieldType::Relation { .. }, Cell::AnyText) => prediction.foreign_key = Some(true),
                    (FieldType::Enum(values), Cell::Exact(Sql::Text(t))) => {
                        prediction.check = tri_or(prediction.check, Some(!values.contains(t)));
                    }
                    (FieldType::Enum(_) | FieldType::Bool, Cell::AnyText | Cell::AnyInt) => {
                        prediction.check = tri_or(prediction.check, None);
                    }
                    (FieldType::Json, Cell::Exact(Sql::Text(t))) => {
                        prediction.check = tri_or(prediction.check, Some(serde_json::from_str::<serde_json::Value>(t).is_err()));
                    }
                    (FieldType::Json, Cell::AnyText) => prediction.check = tri_or(prediction.check, None),
                    (FieldType::Int | FieldType::Date, Cell::Exact(Sql::Integer(i))) => {
                        let max = if field.field_type == FieldType::Int { MAX_INT } else { MAX_DATE };
                        prediction.check = tri_or(prediction.check, Some(!(-max..=max).contains(i)));
                    }
                    (FieldType::Int | FieldType::Date, Cell::AnyInt) => prediction.check = tri_or(prediction.check, None),
                    _ => {}
                }
            }
        }
        for index in collection.indexes.iter().filter(|i| i.unique) {
            let mut keys: Vec<Vec<KeyPart>> = Vec::new();
            let mut unknown = false;
            for row in rows {
                let parts: Option<BTreeMap<String, Sql>> = index.fields.iter().map(|f| row[f].exact().map(|v| (f.clone(), v))).collect();
                match parts {
                    None if index.fields.iter().any(|f| row[f].is_null()) => {}
                    None => unknown = true,
                    Some(values) => {
                        if let Some(key) = unique_key(&values, &index.fields) {
                            if keys.iter().any(|k| same_key(k, &key)) {
                                prediction.unique = Some(true);
                            }
                            keys.push(key);
                        }
                    }
                }
            }
            if unknown && prediction.unique == Some(false) {
                prediction.unique = None;
            }
        }
    }
    prediction
}
