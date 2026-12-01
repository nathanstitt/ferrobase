//! The data layer of Ferrobase: the schema and its access rules, the expression tree for rules and
//! filters, and a SQLite database with one writer thread, migrations and a change feed.
//!
//! A server opens a [`Database`] with a [`Schema`], runs the migrations of each package, checks the
//! tables, then queries with [`Database::query`] and writes with [`Database::write`]. Each write
//! batch that commits goes to [`Options::on_commit`] as a [`Commit`].
mod capture;
pub mod database;
pub mod expr;
mod names;
pub mod scalar;
pub mod schema;

pub use database::{
    Change, Commit, Database, HookError, Hooks, HooksFactory, MigrateError, NoHooks, Op, OpenError, Options, QueryError, Snapshot,
    TableCheckError, TableProblem, WriteError,
};
pub use expr::{Expr, ExprError};
pub use names::{CollectionName, RowId, UserId};
pub use scalar::{Row, Scalar, User};
pub use schema::{Collection, FieldType, Rules, Schema, SchemaError};
