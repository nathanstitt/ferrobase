//! The data layer of Ferrobase: the schema and its access rules, the expression tree for rules and
//! filters, the row rules that can also read another collection (`exists`), and a SQLite database with one writer thread and a change feed.
//!
//! A server reads each package's compiled schema with [`Schema::from_compiled`], merges them, opens a
//! [`Database`] with the merged [`Schema`], runs the migrations and checks the tables through
//! [`Database::with_writer`] (the runner is in `ferrobase-migrate`), then queries with [`Database::query`] and writes with [`Database::write`]. Each write
//! batch that commits goes to [`Options::on_commit`] as a [`Commit`].
mod capture;
pub mod database;
pub mod expr;
mod names;
pub mod rule;
mod rule_sql;
pub mod scalar;
pub mod schema;
mod stamp;
mod write_key;

pub use database::{
    Change, Clock, Commit, DEFAULT_TOMBSTONE_RETENTION, DEFAULT_WRITE_KEY_RETENTION, Database, HookError, Hooks, HooksFactory,
    MAX_DEPENDENT_ROWS, NoHooks, OldRow, Op, OpenError, Options, QueryError, Snapshot, SystemClock, TRIM_INTERVAL, TrimReport, WriteError,
    WriterError,
};
pub use expr::{Expr, ExprError};
pub use names::{CollectionName, NameError, PackageName, RowId, UserId};
pub use rule::{Exists, Operand, ROW_ALIAS, RowRule, RuleTree, UserValue};
pub use scalar::{MAX_DATE, MAX_INT, MAX_JSON_DEPTH, NotAScalar, Row, Scalar, StoredValueError, User, Value};
pub use schema::{Collection, Field, FieldType, FilterSql, Index, OnDelete, Rules, Schema, SchemaError};
pub use write_key::{WriteKey, WriteKeyError};
