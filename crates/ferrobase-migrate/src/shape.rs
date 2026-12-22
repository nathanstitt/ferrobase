//! The shape of a database: its tables, columns, constraints and indexes, as the comparison sees them.
//!
//! A `Shape` is read from SQLite by [`crate::read_shape`], from the database that the migrations made
//! (the current shape) or from the database that the canonical DDL made (the wanted shape). Equality
//! of two shapes is equality of meaning, not of text:
//!
//! - Columns compare by name, not by position: `ALTER TABLE ADD COLUMN` appends a column, so a
//!   migrated table can have another column order than a new one. `Table::columns` keeps the
//!   table's order for messages.
//! - A `CHECK` compares by its normalized text (see [`crate::lex`]). Its constraint name is kept for
//!   messages and does not take part: a hand-written unnamed `CHECK` with the same text is equal.
//! - An index compares by its column list, uniqueness, partial `WHERE` text and any expression,
//!   collation or `DESC` key; its name does not take part. The automatic index of a column `UNIQUE`
//!   constraint is a unique index like any other, so it equals a `CREATE UNIQUE INDEX` on the column.
//!   The automatic index of the primary key is not recorded: the primary key is a column property.
//! - Views, triggers and virtual tables are recorded as [`SchemaObject`]s, so that the comparison
//!   lists them: the generator never makes one, and a trigger can change what a write does.
//! - The exception: the virtual table and the triggers of the search index of a table (the names of
//!   `ferrobase_data::engine().names(table)`) are [`SearchObject`]s of that table. They compare by
//!   their normalized stored SQL, so another tokenizer or a missing trigger is a difference.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use ferrobase_data::{PackageName, Schema};

/// The tables and other schema objects of a database.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Shape {
    /// The tables by name. Tables whose name starts with `_` or `sqlite_` are not read.
    pub tables: BTreeMap<String, Table>,
    /// The views, triggers and virtual tables, in a fixed order.
    pub objects: Vec<SchemaObject>,
}

impl Shape {
    /// The part of the shape that belongs to one package (core for [`PackageName::builtin`]).
    ///
    /// A table belongs to the package of the schema's collection with that table name. A table that no
    /// collection names belongs to the package named by the text before its first `_`, or to core when
    /// it has no `_` or no package of the schema has that name. A trigger belongs to the package of its
    /// table, a view or a virtual table to the package of its own name.
    #[must_use]
    pub fn for_package(&self, schema: &Schema, package: &PackageName) -> Shape {
        let owner = |table: &str| owner_of(schema, table);
        let mine = |table: &str| owner(table) == *package;
        Shape {
            tables: self.tables.iter().filter(|(name, _)| mine(name)).map(|(name, table)| (name.clone(), table.clone())).collect(),
            objects: self.objects.iter().filter(|object| mine(&object.table)).cloned().collect(),
        }
    }

    /// The table `users` alone, with no other object: the part of the app's migrations (the extra fields of `users.ts`).
    #[must_use]
    pub fn users_table(&self) -> Shape {
        Shape {
            tables: self.tables.get(USERS_TABLE).map(|table| (USERS_TABLE.to_string(), table.clone())).into_iter().collect(),
            objects: Vec::new(),
        }
    }
}

/// The built-in table whose extra fields the app declares.
pub(crate) const USERS_TABLE: &str = "users";

/// The package that a table name belongs to (see `Shape::for_package`).
fn owner_of(schema: &Schema, table: &str) -> PackageName {
    if let Some(name) = schema.collections.keys().find(|name| name.table() == table) {
        return name.package().cloned().unwrap_or_else(PackageName::builtin);
    }
    let packages: BTreeSet<&PackageName> = schema.collections.keys().filter_map(|name| name.package()).collect();
    table
        .split_once('_')
        .and_then(|(prefix, _)| packages.into_iter().find(|package| package.as_str() == prefix).cloned())
        .unwrap_or_else(PackageName::builtin)
}

/// One table.
#[derive(Debug, Clone, Eq)]
pub struct Table {
    /// The columns, in the order of the table. Equality compares them by name.
    pub columns: Vec<Column>,
    /// The indexes, sorted. The automatic index of the primary key is not here.
    pub indexes: Vec<IndexShape>,
    /// The `CHECK` constraints that name no column or more than one column. A `CHECK` that names one
    /// column only is that column's [`Column::check`].
    pub checks: BTreeSet<Check>,
    /// True for a `STRICT` table.
    pub strict: bool,
    /// True for a `WITHOUT ROWID` table.
    pub without_rowid: bool,
    /// The virtual table and the triggers of the table's search index, sorted.
    pub search: Vec<SearchObject>,
}

impl Table {
    /// The column with this name.
    #[must_use]
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }

    fn columns_by_name(&self) -> BTreeMap<&str, &Column> {
        self.columns.iter().map(|column| (column.name.as_str(), column)).collect()
    }
}

impl PartialEq for Table {
    fn eq(&self, other: &Table) -> bool {
        self.columns_by_name() == other.columns_by_name()
            && self.indexes == other.indexes
            && self.checks == other.checks
            && self.strict == other.strict
            && self.without_rowid == other.without_rowid
            && self.search == other.search
    }
}

/// One column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The name, as declared.
    pub name: String,
    /// The declared type in upper case. `INT` reads as `INTEGER`: in a `STRICT` table both mean the
    /// same storage.
    pub sql_type: String,
    /// True for `NOT NULL`.
    pub not_null: bool,
    /// The `DEFAULT` in normal form (see [`crate::lex`]).
    pub default: Option<String>,
    /// True for a column of the primary key.
    pub primary_key: bool,
    /// The foreign key of the column.
    pub references: Option<Reference>,
    /// The `CHECK` constraints that name only this column; several are joined with `AND`, sorted.
    pub check: Option<Check>,
    /// The `COLLATE` of the column in upper case; `None` for the default, `BINARY`.
    pub collation: Option<String>,
    /// True for a generated column (`GENERATED ALWAYS AS`).
    pub generated: bool,
    /// The clauses on the column's constraints that change what a write does: `ON CONFLICT`,
    /// `DEFERRABLE`, `AUTOINCREMENT`, and a collation or `DESC` on the primary key. The canonical DDL
    /// has none. A clause of a table constraint is on each column that the constraint names.
    pub clauses: BTreeSet<Clause>,
}

/// The kind of constraint that a [`Clause`] is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConstraintKind {
    /// `PRIMARY KEY`.
    PrimaryKey,
    /// `UNIQUE`.
    Unique,
    /// `NOT NULL`.
    NotNull,
    /// A foreign key.
    ForeignKey,
}

/// A clause on a constraint of a column, such as `ON CONFLICT REPLACE` on its primary key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Clause {
    /// The constraint.
    pub constraint: ConstraintKind,
    /// The clause in upper case: `ON CONFLICT REPLACE`, `DEFERRABLE INITIALLY DEFERRED`,
    /// `AUTOINCREMENT`, `COLLATE NOCASE`, `DESC`.
    pub text: String,
}

/// `ON CONFLICT REPLACE on its primary key`.
impl fmt::Display for Clause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let constraint = match self.constraint {
            ConstraintKind::PrimaryKey => "its primary key",
            ConstraintKind::Unique => "a UNIQUE constraint",
            ConstraintKind::NotNull => "its NOT NULL",
            ConstraintKind::ForeignKey => "its foreign key",
        };
        write!(f, "{} on {constraint}", self.text)
    }
}

/// The foreign key of one column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reference {
    /// The table that the column points to.
    pub table: String,
    /// The column of that table. A `REFERENCES t` with no column names its primary key column.
    pub column: String,
    /// The delete action as SQLite reports it: `NO ACTION`, `RESTRICT`, `CASCADE`, `SET NULL` or `SET DEFAULT`.
    pub on_delete: String,
    /// The update action, in the same form.
    pub on_update: String,
}

/// A `CHECK` constraint. Equality and order use the text only; the name is for messages.
#[derive(Debug, Clone)]
pub struct Check {
    /// The expression in normal form (see [`crate::lex`]).
    pub text: String,
    /// The constraint name (`CONSTRAINT name CHECK ...`), if it has one.
    pub name: Option<String>,
}

impl PartialEq for Check {
    fn eq(&self, other: &Check) -> bool {
        self.text == other.text
    }
}

impl Eq for Check {}

impl PartialOrd for Check {
    fn partial_cmp(&self, other: &Check) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Check {
    fn cmp(&self, other: &Check) -> Ordering {
        self.text.cmp(&other.text)
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// An index. Equality and order leave out the name.
#[derive(Debug, Clone)]
pub struct IndexShape {
    /// The name, for messages.
    pub name: String,
    /// The key columns in index order; `<expression>` for a key that is an expression.
    pub columns: Vec<String>,
    /// True for a unique index.
    pub unique: bool,
    /// The `WHERE` of a partial index, in normal form.
    pub partial: Option<String>,
    /// For an index with an expression key, a collation or `DESC`: its key list in normal form.
    /// The canonical DDL makes no such index.
    pub special: Option<String>,
}

impl IndexShape {
    fn identity(&self) -> (&[String], bool, &Option<String>, &Option<String>) {
        (&self.columns, self.unique, &self.partial, &self.special)
    }
}

impl PartialEq for IndexShape {
    fn eq(&self, other: &IndexShape) -> bool {
        self.identity() == other.identity()
    }
}

impl Eq for IndexShape {}

impl PartialOrd for IndexShape {
    fn partial_cmp(&self, other: &IndexShape) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for IndexShape {
    fn cmp(&self, other: &IndexShape) -> Ordering {
        self.identity().cmp(&other.identity())
    }
}

/// What the index is, without its name or an article: `unique index on (a, b) where "a" > 0`.
impl fmt::Display for IndexShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.unique { "unique index" } else { "index" };
        match &self.special {
            Some(keys) => write!(f, "{kind} on ({keys})")?,
            None => write!(f, "{kind} on ({})", self.columns.join(", "))?,
        }
        if let Some(partial) = &self.partial {
            write!(f, " where {partial}")?;
        }
        Ok(())
    }
}

/// The kind of a [`SchemaObject`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjectKind {
    /// A view.
    View,
    /// A trigger.
    Trigger,
    /// A virtual table, such as an FTS5 table.
    VirtualTable,
}

/// A view, a trigger or a virtual table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SchemaObject {
    /// The kind.
    pub kind: ObjectKind,
    /// The name.
    pub name: String,
    /// For a trigger, its table; for a view or a virtual table, its own name.
    pub table: String,
}

/// The virtual table or a trigger of the search index of a table. Equality and order use the kind, the name and `normal`.
#[derive(Debug, Clone)]
pub struct SearchObject {
    /// [`ObjectKind::VirtualTable`] or [`ObjectKind::Trigger`].
    pub kind: ObjectKind,
    /// The name.
    pub name: String,
    /// The stored SQL, as written, with no `;`.
    pub sql: String,
    /// `lex::normalize(sql)`.
    pub normal: String,
}

impl SearchObject {
    fn identity(&self) -> (ObjectKind, &str, &str) {
        (self.kind, &self.name, &self.normal)
    }
}

impl PartialEq for SearchObject {
    fn eq(&self, other: &SearchObject) -> bool {
        self.identity() == other.identity()
    }
}

impl Eq for SearchObject {}

impl PartialOrd for SearchObject {
    fn partial_cmp(&self, other: &SearchObject) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SearchObject {
    fn cmp(&self, other: &SearchObject) -> Ordering {
        self.identity().cmp(&other.identity())
    }
}

/// The kind and the name, without an article: `trigger _t:fts_ai`, `virtual table _t:fts`.
impl fmt::Display for SearchObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            ObjectKind::Trigger => write!(f, "trigger {}", self.name),
            ObjectKind::VirtualTable => write!(f, "virtual table {}", self.name),
            ObjectKind::View => write!(f, "view {}", self.name),
        }
    }
}

/// `the view v`, `the trigger t on notes_notes`, `the virtual table search`.
impl fmt::Display for SchemaObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            ObjectKind::View => write!(f, "the view {}", self.name),
            ObjectKind::Trigger => write!(f, "the trigger {} on {}", self.name, self.table),
            ObjectKind::VirtualTable => write!(f, "the virtual table {}", self.name),
        }
    }
}
