//! Database shapes for the migration generator and the start-up check.
//!
//! A [`Shape`] is the part of a SQLite database that a schema decides: tables, columns, types,
//! `NOT NULL`, defaults, the primary key, foreign keys, `CHECK` constraints and indexes.
//! [`read_shape`] reads it from any database; [`wanted_shape`] builds the database that the canonical
//! DDL of a schema makes ([`create_statements`]) and reads it back; [`compare`] lists the
//! [`Difference`]s between two shapes. [`sql`] is the one place that writes a value or a name into SQL.
mod compare;
mod ddl;
pub mod lex;
mod read;
mod shape;
pub mod sql;

pub use compare::{ColumnChange, Difference, compare};
pub use ddl::{DdlError, addable_in_place, column_definition, create_statements, index_name, index_statement, wanted_shape};
pub use read::{ShapeError, read_shape};
pub use shape::{Check, Clause, Column, ConstraintKind, IndexShape, ObjectKind, Reference, SchemaObject, Shape, Table};
