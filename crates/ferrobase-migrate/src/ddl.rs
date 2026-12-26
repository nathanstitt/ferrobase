//! The canonical DDL of a schema: the SQL text that the generator writes for a new table, column or
//! index, and the wanted shape that it gives.
//!
//! A table:
//!
//! ```sql
//! CREATE TABLE "<table>" (
//!     "id" TEXT PRIMARY KEY NOT NULL,
//!     <one line per field, in name order>,
//!     "_version" INTEGER NOT NULL DEFAULT 1,
//!     "_seq" INTEGER NOT NULL DEFAULT 0
//! ) STRICT;
//! CREATE INDEX "ix_<table>:_seq" ON "<table>" ("_seq");
//! ```
//!
//! `_seq` ([`SEQ_COLUMN`]) holds the sequence number of the commit that last changed the row; the
//! writer of `ferrobase-data` sets it, and a reconnect reads the rows changed after a number through
//! its index. Like `_version` it is not a field. Its index comes after the schema's indexes.
//!
//! A collection with search has the layout with the document key `_doc` ([`DOC_COLUMN`]):
//!
//! ```sql
//! CREATE TABLE "<table>" (
//!     "id" TEXT NOT NULL UNIQUE,
//!     <one line per field, in name order>,
//!     "_version" INTEGER NOT NULL DEFAULT 1,
//!     "_seq" INTEGER NOT NULL DEFAULT 0,
//!     "_doc" INTEGER PRIMARY KEY
//! ) STRICT;
//! ```
//!
//! `_doc` is the rowid of the table under a name: SQLite assigns it on insert, and the search index
//! refers to a row by it. `id` stays unique and not null, so a relation references `"id"` as before.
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
//!   `CHECK (json_valid("f"))`, an int `CHECK ("f" BETWEEN -9007199254740991 AND 9007199254740991)`
//!   (JavaScript's safe integers) and a date `CHECK ("f" BETWEEN -8640000000000000 AND 8640000000000000)`
//!   (the range of a JavaScript `Date`). For a nullable field, each of them passes NULL: `NULL IN (...)`,
//!   `json_valid(NULL)` and `NULL BETWEEN ...` are NULL, and SQLite fails a `CHECK` only when it is
//!   false (tests assert it on the bundled SQLite). `id` and `_version` have no check.
//! - `NOT NULL` when the field cannot hold null; `DEFAULT <literal>` from [`crate::sql::literal`].
//! - An index is `CREATE [UNIQUE] INDEX "ix_<table>:<field>,..." ON "<table>" ("<field>", ...);`.
//!   A table or field name cannot hold `:` or `,`, so the name is unique for each table and field
//!   list; with `_` as the separator, `notes_a` on `(b_c)`, `notes_a` on `(b, c)` and `notes_a_b` on
//!   `(c)` had one name. Two indexes of one collection on the same fields are an error. Names are not
//!   shortened: SQLite has no practical length limit. The comparison does not use index names.
//! - A `REFERENCES` to a table that does not exist yet is allowed at `CREATE TABLE` time, so the
//!   tables need no dependency order (a test asserts it).
//! - A collection with search gets, after its indexes, the objects of its search index: the
//!   statements of `ferrobase_data::engine().objects(..).create` ([`search_statements`]). A new table
//!   has no rows, so its index needs no fill.
use std::collections::BTreeSet;

use ferrobase_data::{Collection, Field, FieldType, Index, MAX_DATE, MAX_INT, OnDelete, Schema};

use crate::{
    lex::{self, TokenKind},
    read::{ShapeError, read_shape},
    shape::{Check, Column, IndexShape, Shape, Table},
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
    /// Two indexes of one collection have the same name: the same fields.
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
    /// A table of a shape has something that [`create_from_shape`] does not write.
    #[error("the table {table} cannot be written from its shape: {reason}")]
    NotWritable {
        /// The table name.
        table: String,
        /// What cannot be written.
        reason: String,
    },
}

/// The check of an `int` or a `date` column: `"c" BETWEEN -<max> AND <max>`.
pub(crate) fn range_check(column: &str, max: i64) -> String {
    format!("{column} BETWEEN -{max} AND {max}")
}

/// The check of a `yjs` column (`column` is quoted): a document id of 26 characters whose first character is 0-7.
pub(crate) fn yjs_check(column: &str) -> String {
    format!("length({column}) = 26 AND {column} GLOB '[0-7]*'")
}

/// The name of the `CHECK` constraint of a field.
fn check_name(table: &str, field: &str) -> String {
    format!("ck_{table}_{field}")
}

/// The system column of every table that holds the sequence number of the commit that last changed
/// the row. Like `_version`, it is not a field: no field name can start with `_`.
pub const SEQ_COLUMN: &str = "_seq";

/// The system column of the table of a collection with search: the document key, the rowid of the
/// table under a name, by which the search index refers to a row. Like `_seq`, it is not a field.
pub const DOC_COLUMN: &str = "_doc";

/// The name of the index on [`SEQ_COLUMN`]: `ix_<table>:_seq`. A field name cannot start with `_`, so
/// no index of the schema has this name.
#[must_use]
pub fn seq_index_name(table: &str) -> String {
    format!("ix_{table}:{SEQ_COLUMN}")
}

/// The name of the index on these fields: `ix_<table>:<field1>,<field2>`. One source with the write path, which finds an
/// index by this name (`ferrobase_data::index_name`).
#[must_use]
pub fn index_name(table: &str, fields: &[String]) -> String {
    ferrobase_data::index_name(table, fields)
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
    let sql_type = field.field_type.column_type();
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
        FieldType::Json => Some(match field.max_bytes {
            Some(max) => format!("json_valid({column}) AND octet_length({column}) <= {max}"),
            None => format!("json_valid({column})"),
        }),
        FieldType::Int => Some(range_check(&column, MAX_INT)),
        FieldType::Date => Some(range_check(&column, MAX_DATE)),
        // A file id and a document id are ULIDs of 26 characters; there is no foreign key, as a file or a document is
        // not a row of a collection.
        FieldType::File(_) => Some(format!("length({column}) = 26")),
        // A document id also starts with 0-7, as a ULID does. The check differs from the check of a file column, so the
        // shape of a table tells a `yjs` column apart: the migration runner checks a step of documents on it (Task 6, I3c).
        FieldType::Yjs(_) => Some(yjs_check(&column)),
        // `maxBytes` counts bytes; `length` of a text counts characters. The limit is a validated integer of the schema.
        FieldType::Text => field.max_bytes.map(|max| format!("octet_length({column}) <= {max}")),
        FieldType::Real | FieldType::Relation { .. } => None,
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

/// The column definitions of a table of the schema, in table order: `id`, the fields in name order,
/// `_version`, `_seq`, and [`DOC_COLUMN`] for a collection with search.
pub(crate) fn column_definitions(schema: &Schema, table: &str) -> Result<Vec<(String, String)>, DdlError> {
    let collection = collection_of(schema, table).ok_or_else(|| DdlError::NoTable { table: table.to_string() })?;
    let searched = collection.search.is_some();
    let id = if searched { "TEXT NOT NULL UNIQUE" } else { "TEXT PRIMARY KEY NOT NULL" };
    let mut columns = vec![("id".to_string(), format!("{} {id}", ident("id")))];
    for (name, field) in collection.fields.iter().filter(|(name, _)| *name != "id") {
        columns.push((name.clone(), column_definition(table, name, field)?));
    }
    columns.push(("_version".to_string(), format!("{} INTEGER NOT NULL DEFAULT 1", ident("_version"))));
    columns.push((SEQ_COLUMN.to_string(), format!("{} INTEGER NOT NULL DEFAULT 0", ident(SEQ_COLUMN))));
    if searched {
        columns.push((DOC_COLUMN.to_string(), format!("{} INTEGER PRIMARY KEY", ident(DOC_COLUMN))));
    }
    Ok(columns)
}

/// The `CREATE TABLE` statement of a table of the schema under the name `physical`. The constraint
/// names stay those of `table`: a rebuild creates the table under a temporary name and renames it.
pub(crate) fn create_table_statement(schema: &Schema, table: &str, physical: &str) -> Result<String, DdlError> {
    let lines: Vec<String> = column_definitions(schema, table)?.into_iter().map(|(_, definition)| definition).collect();
    Ok(format!("CREATE TABLE {} (\n    {}\n) STRICT;", ident(physical), lines.join(",\n    ")))
}

/// The `CREATE INDEX` statement of the index on [`SEQ_COLUMN`].
pub(crate) fn seq_index_statement(table: &str) -> String {
    format!("CREATE INDEX {} ON {} ({});", ident(&seq_index_name(table)), ident(table), ident(SEQ_COLUMN))
}

/// The `CREATE INDEX` statements of a table of the schema, in schema order, then the index on [`SEQ_COLUMN`].
pub(crate) fn index_statements(schema: &Schema, table: &str) -> Result<Vec<String>, DdlError> {
    let collection = collection_of(schema, table).ok_or_else(|| DdlError::NoTable { table: table.to_string() })?;
    let mut names = BTreeSet::new();
    let mut statements = Vec::new();
    for index in &collection.indexes {
        let name = index_name(table, &index.fields);
        if !names.insert(name.clone()) {
            return Err(DdlError::DuplicateIndex { table: table.to_string(), name });
        }
        statements.push(index_statement(table, index));
    }
    statements.push(seq_index_statement(table));
    Ok(statements)
}

/// The index of a table of the schema with these fields and this uniqueness.
pub(crate) fn schema_index<'s>(schema: &'s Schema, table: &str, fields: &[String], unique: bool) -> Option<&'s Index> {
    collection_of(schema, table)?.indexes.iter().find(|index| index.fields == fields && index.unique == unique)
}

/// The field of a table of the schema.
pub(crate) fn schema_field<'s>(schema: &'s Schema, table: &str, field: &str) -> Option<&'s Field> {
    collection_of(schema, table)?.fields.get(field)
}

/// The statements of the search index of a table of the schema: empty for a collection with no `search`.
///
/// # Errors
///
/// No collection with that table.
pub fn search_statements(schema: &Schema, table: &str) -> Result<Vec<String>, DdlError> {
    let collection = collection_of(schema, table).ok_or_else(|| DdlError::NoTable { table: table.to_string() })?;
    Ok(collection.search.as_ref().map_or_default(|index| ferrobase_data::engine().objects(table, index).create))
}

/// The canonical DDL of one table: `CREATE TABLE ... STRICT;`, then its indexes in schema order, then
/// the index on [`SEQ_COLUMN`], then the objects of its search index ([`search_statements`]).
///
/// # Errors
///
/// No collection with that table, two indexes with one name, or a default or an enum value with no SQL literal.
pub fn create_statements(schema: &Schema, table: &str) -> Result<Vec<String>, DdlError> {
    let mut statements = vec![create_table_statement(schema, table, table)?];
    statements.extend(index_statements(schema, table)?);
    statements.extend(search_statements(schema, table)?);
    Ok(statements)
}

/// The shape of the database that the canonical DDL of every collection of the schema makes, with the
/// search objects of each table. Use
/// [`Shape::for_package`] for one package.
///
/// # Errors
///
/// The DDL cannot be made or does not run, or the result cannot be read.
pub fn wanted_shape(schema: &Schema) -> Result<Shape, ShapeError> {
    let conn = ferrobase_data::connection::open_in_memory()?;
    for name in schema.collections.keys() {
        let table = name.table();
        for statement in create_statements(schema, &table).map_err(ShapeError::Ddl)? {
            conn.execute_batch(&statement).map_err(|source| ShapeError::Build { table: table.clone(), source })?;
        }
    }
    read_shape(&conn)
}

/// The DDL of a table of a shape: `CREATE TABLE`, then a `CREATE INDEX` for each index that is not
/// the automatic index of a `UNIQUE` constraint (that one is a `UNIQUE` table constraint in the
/// `CREATE TABLE`). [`crate::read_shape`] reads the result back as an equal shape. The down of a
/// migration uses it: the old shape is all that it has, and it may come from a hand-written migration.
///
/// The text follows the canonical DDL, so that the shape of a canonical table is written back as the
/// canonical text (with the indexes in name order): the columns in table order, then a composite
/// primary key, the checks that carry a conflict clause, the `UNIQUE` constraints and the table checks.
/// A default that is more than one literal is written in parentheses. `ON DELETE` and `ON UPDATE` are
/// left out when they are `NO ACTION`.
///
/// # Errors
///
/// [`DdlError::NotWritable`] for a generated column (the shape does not keep its expression) and for
/// a column with a [`crate::Clause`] (the shape does not keep where the clause was written).
pub fn create_from_shape(name: &str, table: &Table) -> Result<Vec<String>, DdlError> {
    let mut statements = vec![shape_table_statement(name, name, table)?];
    statements.extend(table.indexes.iter().filter_map(|index| shape_index_statement(name, index)));
    Ok(statements)
}

/// True for the automatic index of a `UNIQUE` constraint, which no `CREATE INDEX` can make.
pub(crate) fn automatic(index: &IndexShape) -> bool {
    index.name.starts_with("sqlite_")
}

fn index_keys(index: &IndexShape) -> String {
    index.special.clone().unwrap_or_else(|| index.columns.iter().map(|column| ident(column)).collect::<Vec<_>>().join(", "))
}

/// The `CREATE INDEX` of an index of a shape, or `None` for an automatic index.
pub(crate) fn shape_index_statement(table: &str, index: &IndexShape) -> Option<String> {
    if automatic(index) {
        return None;
    }
    let unique = if index.unique { "UNIQUE " } else { "" };
    let condition = index.partial.as_ref().map_or_default(|partial| format!(" WHERE {partial}"));
    Some(format!("CREATE {unique}INDEX {} ON {} ({}){condition};", ident(&index.name), ident(table), index_keys(index)))
}

/// A check's text without a trailing conflict clause, and the clause. The reader makes the clause of a
/// table `CHECK` part of its text; SQLite takes it only after the parenthesis of a table `CHECK`.
fn split_conflict(text: &str) -> (&str, Option<&str>) {
    const ACTIONS: [&str; 5] = ["ROLLBACK", "ABORT", "FAIL", "IGNORE", "REPLACE"];
    match text.rfind(" ON CONFLICT ") {
        Some(at) if ACTIONS.contains(&&text[at + " ON CONFLICT ".len()..]) => (&text[..at], Some(&text[at + 1..])),
        _ => (text, None),
    }
}

fn check_sql(check: &Check) -> String {
    let (text, clause) = split_conflict(&check.text);
    let name = check.name.as_ref().map_or_default(|name| format!("CONSTRAINT {} ", ident(name)));
    let clause = clause.map_or_default(|clause| format!(" {clause}"));
    format!("{name}CHECK ({text}){clause}")
}

/// A default as `DEFAULT` takes it: one literal, a signed number, a keyword or a double-quoted word
/// bare, anything else in parentheses. A double-quoted word is a string only where it is bare
/// (SQLite's double-quoted-string misfeature); in parentheses it is a column name, which a default
/// cannot use.
fn default_sql(text: &str) -> String {
    if bare_default(text) { text.to_string() } else { format!("({text})") }
}

fn bare_default(text: &str) -> bool {
    let Ok(tokens) = lex::tokenize(text) else { return false };
    let literal = |kind: TokenKind| matches!(kind, TokenKind::Str | TokenKind::Num | TokenKind::Blob);
    match tokens.as_slice() {
        [one] => literal(one.kind) || one.kind == TokenKind::Ident || ["NULL", "TRUE", "FALSE"].iter().any(|word| one.is_word(word)),
        [sign, number] => sign.kind == TokenKind::Op && matches!(sign.text, "-" | "+") && number.kind == TokenKind::Num,
        _ => false,
    }
}

fn not_writable(table: &str, reason: String) -> DdlError {
    DdlError::NotWritable { table: table.to_string(), reason }
}

/// The definition of a column of a shape. `single_key` is true when the table's primary key is this
/// one column.
pub(crate) fn shape_column_definition(table: &str, column: &Column, single_key: bool) -> Result<String, DdlError> {
    if column.generated {
        return Err(not_writable(
            table,
            format!("the column {} is a generated column, and the shape does not keep its expression", column.name),
        ));
    }
    if let Some(clause) = column.clauses.iter().next() {
        return Err(not_writable(table, format!("the column {} has {clause}, which the generator does not write", column.name)));
    }
    let mut sql = ident(&column.name);
    if !column.sql_type.is_empty() {
        sql.push_str(&format!(" {}", column.sql_type));
    }
    if column.primary_key && single_key {
        sql.push_str(" PRIMARY KEY");
    }
    if column.not_null {
        sql.push_str(" NOT NULL");
    }
    if let Some(default) = &column.default {
        sql.push_str(&format!(" DEFAULT {}", default_sql(default)));
    }
    if let Some(collation) = &column.collation {
        sql.push_str(&format!(" COLLATE {collation}"));
    }
    if let Some(check) = column.check.as_ref().filter(|check| split_conflict(&check.text).1.is_none()) {
        sql.push_str(&format!(" {}", check_sql(check)));
    }
    if let Some(reference) = &column.references {
        sql.push_str(&format!(" REFERENCES {}({})", ident(&reference.table), ident(&reference.column)));
        for (event, action) in [("DELETE", &reference.on_delete), ("UPDATE", &reference.on_update)] {
            if action != "NO ACTION" {
                sql.push_str(&format!(" ON {event} {action}"));
            }
        }
    }
    Ok(sql)
}

/// True when `ALTER TABLE ADD COLUMN` with [`shape_column_definition`] works on a table with rows: the
/// rule of [`addable_in_place`] for a column of a shape. SQLite also refuses a primary key, a
/// generated column, a default in parentheses or of the current time, a check that needs a table
/// constraint, and a reference with a default that is not null (with foreign keys on).
pub(crate) fn shape_column_addable(column: &Column) -> bool {
    let default_ok = column.default.as_deref().is_none_or(bare_default);
    let reference_ok = column.references.is_none() || column.default.as_deref().is_none_or(|default| default == "NULL");
    let check_ok = column.check.as_ref().is_none_or(|check| split_conflict(&check.text).1.is_none());
    !column.primary_key
        && !column.generated
        && column.clauses.is_empty()
        && (!column.not_null || column.default.is_some())
        && default_ok
        && reference_ok
        && check_ok
}

/// The `CREATE TABLE` of a table of a shape under the name `physical` (see [`create_from_shape`]).
pub(crate) fn shape_table_statement(name: &str, physical: &str, table: &Table) -> Result<String, DdlError> {
    let keys: Vec<&Column> = table.columns.iter().filter(|column| column.primary_key).collect();
    let mut lines = Vec::new();
    for column in &table.columns {
        lines.push(shape_column_definition(name, column, keys.len() == 1)?);
    }
    if keys.len() > 1 {
        lines.push(format!("PRIMARY KEY ({})", keys.iter().map(|column| ident(&column.name)).collect::<Vec<_>>().join(", ")));
    }
    for check in table.columns.iter().filter_map(|column| column.check.as_ref()) {
        if split_conflict(&check.text).1.is_some() {
            lines.push(check_sql(check));
        }
    }
    for index in table.indexes.iter().filter(|index| automatic(index)) {
        lines.push(format!("UNIQUE ({})", index_keys(index)));
    }
    lines.extend(table.checks.iter().map(check_sql));
    let options: Vec<&str> = [(table.strict, "STRICT"), (table.without_rowid, "WITHOUT ROWID")]
        .into_iter()
        .filter_map(|(on, option)| on.then_some(option))
        .collect();
    let options = if options.is_empty() { String::new() } else { format!(" {}", options.join(", ")) };
    Ok(format!("CREATE TABLE {} (\n    {}\n){options};", ident(physical), lines.join(",\n    ")))
}
