//! The canonical DDL of a schema: the SQL text that the generator writes for a new table, column or
//! index, and the wanted shape that it gives.
//!
//! A table:
//!
//! ```sql
//! CREATE TABLE "<table>" (
//!     "id" TEXT PRIMARY KEY NOT NULL,
//!     <one line per field, in name order>,
//!     "_version" INTEGER NOT NULL DEFAULT 1
//! ) STRICT;
//! ```
//!
//! Decisions:
//! - The fields come in name order: the schema model is a `BTreeMap` and keeps no declaration order,
//!   and name order makes the output deterministic. A later `ALTER TABLE ADD COLUMN` appends, so the
//!   comparison does not look at column order.
//! - Types: text, enum, json and relation are `TEXT`; int, bool and date are `INTEGER`; real is `REAL`.
//! - Every constraint is on its column's line (`CONSTRAINT "ck_<table>_<field>" CHECK (...)`,
//!   `REFERENCES "<target>"("id") ON DELETE ...`), so that `ALTER TABLE ADD COLUMN` takes the same
//!   text as `CREATE TABLE`: see [`column_definition`].
//! - A bool has `CHECK ("f" IN (0, 1))`, an enum `CHECK ("f" IN ('a', 'b'))`, a json field
//!   `CHECK (json_valid("f"))`. For a nullable field, each of them passes NULL: `NULL IN (...)` and
//!   `json_valid(NULL)` are NULL, and SQLite fails a `CHECK` only when it is false (a test asserts
//!   it on the bundled SQLite).
//! - `NOT NULL` when the field cannot hold null; `DEFAULT <literal>` from [`crate::sql::literal`].
//! - An index is `CREATE [UNIQUE] INDEX "ix_<table>_<field>_..." ON "<table>" ("<field>", ...);`.
//!   Two indexes of one collection with the same name are an error. Names are not shortened:
//!   SQLite has no practical length limit.
//! - A `REFERENCES` to a table that does not exist yet is allowed at `CREATE TABLE` time, so the
//!   tables need no dependency order (a test asserts it).
use std::collections::BTreeSet;

use ferrobase_data::{Collection, Field, FieldType, Index, OnDelete, Schema};
use rusqlite::Connection;

use crate::{
    read::{ShapeError, read_shape},
    shape::Shape,
    sql::{LiteralError, ident, literal},
};

/// Why the canonical DDL cannot be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DdlError {
    /// No collection of the schema has this table.
    #[error("the schema has no collection with the table {table}")]
    NoTable {
        /// The table name.
        table: String,
    },
    /// Two indexes of one collection have the same name: the same fields, or field names that join to the same text.
    #[error("the table {table} has two indexes with the name {name}")]
    DuplicateIndex {
        /// The table name.
        table: String,
        /// The index name.
        name: String,
    },
    /// The default or an enum value of a field has no SQL literal.
    #[error("a value of {table}.{field} cannot be written as SQL")]
    Literal {
        /// The table name.
        table: String,
        /// The field name.
        field: String,
        /// Why.
        #[source]
        source: LiteralError,
    },
}

/// The name of the `CHECK` constraint of a field.
fn check_name(table: &str, field: &str) -> String {
    format!("ck_{table}_{field}")
}

/// The name of the index on these fields: `ix_<table>_<field1>_<field2>`.
#[must_use]
pub fn index_name(table: &str, fields: &[String]) -> String {
    format!("ix_{table}_{}", fields.join("_"))
}

/// The `CREATE [UNIQUE] INDEX` statement of an index, with its `;`.
#[must_use]
pub fn index_statement(table: &str, index: &Index) -> String {
    let unique = if index.unique { "UNIQUE " } else { "" };
    let columns: Vec<String> = index.fields.iter().map(|field| ident(field)).collect();
    format!("CREATE {unique}INDEX {} ON {} ({});", ident(&index_name(table, &index.fields)), ident(table), columns.join(", "))
}

/// The column definition of a field, as `CREATE TABLE` and `ALTER TABLE ADD COLUMN` take it.
///
/// # Errors
///
/// A default or an enum value with no SQL literal.
pub fn column_definition(table: &str, name: &str, field: &Field) -> Result<String, DdlError> {
    let column = ident(name);
    let sql_type = match field.field_type {
        FieldType::Text | FieldType::Enum(_) | FieldType::Json | FieldType::Relation { .. } => "TEXT",
        FieldType::Int | FieldType::Bool | FieldType::Date => "INTEGER",
        FieldType::Real => "REAL",
    };
    let mut sql = format!("{column} {sql_type}");
    if !field.nullable() {
        sql.push_str(" NOT NULL");
    }
    if let Some(default) = &field.default {
        let text = literal(default).map_err(|source| DdlError::Literal { table: table.to_string(), field: name.to_string(), source })?;
        sql.push_str(&format!(" DEFAULT {text}"));
    }
    let check = match &field.field_type {
        FieldType::Bool => Some(format!("{column} IN (0, 1)")),
        FieldType::Enum(values) => {
            let values = values
                .iter()
                .map(|value| literal(&ferrobase_data::Value::Text(value.clone())))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|source| DdlError::Literal { table: table.to_string(), field: name.to_string(), source })?;
            Some(format!("{column} IN ({})", values.join(", ")))
        }
        FieldType::Json => Some(format!("json_valid({column})")),
        _ => None,
    };
    if let Some(check) = check {
        sql.push_str(&format!(" CONSTRAINT {} CHECK ({check})", ident(&check_name(table, name))));
    }
    if let FieldType::Relation { target, on_delete } = &field.field_type {
        let action = match on_delete {
            OnDelete::Restrict => "RESTRICT",
            OnDelete::Cascade => "CASCADE",
            OnDelete::SetNull => "SET NULL",
        };
        sql.push_str(&format!(" REFERENCES {}({}) ON DELETE {action}", ident(&target.table()), ident("id")));
    }
    Ok(sql)
}

/// True when SQLite can add the field's column to a table that has rows by `ALTER TABLE ADD COLUMN`
/// with [`column_definition`]: a field that can hold null (the rows get null, also for a relation,
/// with foreign keys on), or a field with a default (the rows get the default; its `CHECK` holds,
/// as the schema checks the default). A field that cannot hold null and has no default needs a value
/// for the existing rows, which `ADD COLUMN` cannot give; a relation never has a default. Each case is
/// tested against SQLite on a table with a row.
#[must_use]
pub fn addable_in_place(field: &Field) -> bool {
    field.nullable() || field.default.is_some()
}

fn collection_of<'s>(schema: &'s Schema, table: &str) -> Option<&'s Collection> {
    schema.collections.iter().find(|(name, _)| name.table() == table).map(|(_, collection)| collection)
}

/// The canonical DDL of one table: `CREATE TABLE ... STRICT;`, then its indexes in schema order.
///
/// # Errors
///
/// No collection with that table, two indexes with one name, or a default or an enum value with no SQL literal.
pub fn create_statements(schema: &Schema, table: &str) -> Result<Vec<String>, DdlError> {
    let collection = collection_of(schema, table).ok_or_else(|| DdlError::NoTable { table: table.to_string() })?;
    let mut lines = vec![format!("{} TEXT PRIMARY KEY NOT NULL", ident("id"))];
    for (name, field) in collection.fields.iter().filter(|(name, _)| *name != "id") {
        lines.push(column_definition(table, name, field)?);
    }
    lines.push(format!("{} INTEGER NOT NULL DEFAULT 1", ident("_version")));
    let mut statements = vec![format!("CREATE TABLE {} (\n    {}\n) STRICT;", ident(table), lines.join(",\n    "))];
    let mut names = BTreeSet::new();
    for index in &collection.indexes {
        let name = index_name(table, &index.fields);
        if !names.insert(name.clone()) {
            return Err(DdlError::DuplicateIndex { table: table.to_string(), name });
        }
        statements.push(index_statement(table, index));
    }
    Ok(statements)
}

/// The shape of the database that the canonical DDL of every collection of the schema makes. Use
/// [`Shape::for_package`] for one package.
///
/// # Errors
///
/// The DDL cannot be made or does not run, or the result cannot be read.
pub fn wanted_shape(schema: &Schema) -> Result<Shape, ShapeError> {
    let conn = Connection::open_in_memory()?;
    for name in schema.collections.keys() {
        let table = name.table();
        for statement in create_statements(schema, &table).map_err(ShapeError::Ddl)? {
            conn.execute_batch(&statement).map_err(|source| ShapeError::Build { table: table.clone(), source })?;
        }
    }
    read_shape(&conn)
}
