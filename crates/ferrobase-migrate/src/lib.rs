//! Database shapes for the migration generator and the start-up check.
//!
//! A [`Shape`] is the part of a SQLite database that a schema decides: tables, columns, types,
//! `NOT NULL`, defaults, the primary key, foreign keys, `CHECK` constraints and indexes.
//! [`read_shape`] reads it from any database; [`wanted_shape`] builds the database that the canonical
//! DDL of a schema makes ([`create_statements`]) and reads it back; [`compare`](fn@compare) lists the
//! [`Difference`]s between two shapes. [`sql`] is the one place that writes a value or a name into SQL.
//!
//! [`generate`](fn@generate) writes the next migration of a package from the current shape, the schema and the
//! developer's [`Decisions`]; [`render`] gives its file text and [`parse`] reads a file back.
//!
//! [`up`] and [`down`] run the migration files of the packages and keep the `_migrations` ledger;
//! [`check_shape`] compares the tables of a database with a schema at start-up.
mod app_users;
mod compare;
mod ddl;
mod decisions;
mod file;
mod file_steps;
mod generate;
pub mod lex;
mod read;
mod run;
mod shape;
pub mod sql;

pub use compare::{ColumnChange, Difference, compare};
pub use ddl::{
    DOC_COLUMN, DdlError, SEQ_COLUMN, addable_in_place, column_definition, create_from_shape, create_statements, index_name,
    index_statement, search_statements, seq_index_name, wanted_shape,
};
pub use decisions::{Alternative, Decisions, FlagError, Needed, Path};
pub use file::{FORMAT, FileError, ParsedMigration, down_section, parse, parse_down, render};
pub use file_steps::{FileField, FileStep};
pub use generate::{Down, GenerateError, Migration, generate, generate_app_users, generate_part};
pub use read::{ShapeError, read_shape};
// `Down` of `run` is exported as `LedgerDown`: `Down` is already the section of a generated migration.
pub use run::Down as LedgerDown;
pub use run::{
    Applied, AppliedStatus, DataStep, Direction, LedgerEntry, Loss, MigrationFile, Mismatch, OperationRun, OperationWork,
    PackageMigrations, PackageStatus, RunError, ShapeCheckError, ShapeMismatch, SkipDataSteps, Violation, check_shape, checksum, down,
    down_in, down_losses, down_with, downgrade_downs, file_checksum, files_with_no_down, ledger, leftover_objects,
    refuse_old_builtin_ledger, run_operation, run_statements, status, up, up_with,
};
pub use shape::{Check, Clause, Column, ConstraintKind, IndexShape, ObjectKind, Reference, SchemaObject, SearchObject, Shape, Table};
