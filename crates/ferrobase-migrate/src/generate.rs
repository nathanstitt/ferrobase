//! The generator: from the current shape of a package, its schema and the developer's decisions, the
//! `up` statements, the `down` statements, and what each of them loses.
//!
//! # Planning
//!
//! The generator compares the package's part of the current shape with the wanted shape
//! ([`Shape::for_package`], [`crate::compare`](fn@crate::compare)) and plans table by table:
//!
//! - A table that the schema wants and the database does not have: `CREATE TABLE` and its indexes.
//! - A table that the database has and the schema does not: `DROP TABLE`, with `--allow-drop`.
//! - A table in both: either in-place steps, or ONE rebuild that reaches the wanted table in a single
//!   step; never both. In place only when every difference is a new column that `ALTER TABLE ADD
//!   COLUMN` can add ([`crate::addable_in_place`]), a new index or an extra index (not the automatic
//!   index of a `UNIQUE` constraint, and not a new index whose name a kept index has). The steps run
//!   in this order: `DROP INDEX`, `ADD COLUMN`, `CREATE INDEX`. Every other difference (a type,
//!   `NOT NULL`, a default, a reference, a delete action, a `CHECK`, a collation, a clause, `STRICT`,
//!   `WITHOUT ROWID`), a dropped column and a renamed column make a rebuild. `ALTER TABLE RENAME
//!   COLUMN` and `DROP COLUMN` are not used: the rebuild is one tested path, and `DROP COLUMN` refuses a
//!   column that an index, a constraint or a foreign key uses.
//! - A renamed collection is always a rebuild into the new name, so that its constraint and index
//!   names are those of the new name. A table that references the renamed table has another
//!   reference target in the wanted shape, so the comparison makes it a rebuild too, in the same
//!   migration: with foreign keys off, `DROP TABLE` does not touch it, and its old `REFERENCES` text
//!   would dangle.
//! - A view, a trigger or a virtual table of the package is refused before anything else
//!   ([`GenerateError::ObjectsNotDeclared`]): the generator never drops what it did not make, and a
//!   rebuild would drop a trigger of the table without a word.
//!
//! - The search objects of a table (the virtual table and the triggers of its search index, spec section
//!   7.2) never make a rebuild. The drop statements come from the CURRENT shape of the old table: each
//!   trigger in name order, then the virtual table (the triggers before the virtual table, always). A
//!   rebuild of a table with search objects always drops them first, and a rebuild into a table that
//!   has search makes them after the rename and fills the index
//!   (`ferrobase_data::engine().names(..).fill`). With no rebuild, the objects are dropped and made
//!   again, with the fill, only when they differ. A new table gets its objects after its indexes, with no
//!   fill (it has no rows); a dropped table loses its objects before its `DROP TABLE`. The index is
//!   derived from the rows, so no change of search needs a decision or loses data.
//!
//! The order of `up`: new tables (in name order; a `REFERENCES` to a table that does not exist yet is
//! legal), then rebuilds and in-place steps (tables in name order), then the dropped tables. Each
//! rebuild or in-place step starts with the drop of its old search objects and ends with its new ones.
//!
//! # The rebuild
//!
//! ```sql
//! DROP TRIGGER "_<old>:fts_..."; DROP TABLE "_<old>:fts";   -- when the old table has search objects
//! CREATE TABLE "_new_<t>" (...) STRICT;   -- the canonical DDL; constraint names use <t>
//! INSERT INTO "_new_<t>" (<columns>) SELECT <expressions> FROM "<old>";
//! DROP TABLE "<old>";
//! ALTER TABLE "_new_<t>" RENAME TO "<t>";
//! CREATE INDEX ...;                        -- every wanted index of <t>
//! CREATE VIRTUAL TABLE "_<t>:fts" ...; INSERT ... ('rebuild'); CREATE TRIGGER ...;   -- when <t> has search
//! ```
//!
//! - The runner runs it with foreign keys off, in one transaction, and runs `foreign_key_check` before
//!   the commit (spec section 7). Then `DROP TABLE` runs no delete action, and the `REFERENCES "<t>"`
//!   of other tables (and of `<t>` itself) name the renamed table again: the rename rewrites only the
//!   references to `_new_<t>`, and none exists. Tests assert both with `pragma_foreign_key_list`.
//! - The temporary name starts with `_`. A collection name cannot start with `_`, so no table of a
//!   schema can have it, and [`crate::read_shape`] does not read it. A failed migration rolls back,
//!   which removes the temporary table: no cleanup statement is needed (a test runs a failed rebuild
//!   and then the same migration again).
//! - No statement commits, and none is a `PRAGMA`, `BEGIN`, `COMMIT`, `VACUUM` or `ATTACH`.
//!
//! # Copy expressions
//!
//! A column of the new table gets, in the `SELECT` of the rebuild:
//!
//! - a column of the old table (same name, or the old name of a rename) with the same kind: `"c"`;
//! - of another kind (with `--allow-cast`, and `--allow-lossy` for a lossy cell): the matrix below;
//! - an enum that the old values may not fit (an enum that loses values, or another kind that becomes
//!   an enum), with `--backfill`: `CASE WHEN e IN (<values>) THEN e ELSE <backfill> END`, with
//!   `e IS NULL OR` in front for a field that can hold null, so that null stays null;
//! - a column that becomes `NOT NULL`: `COALESCE(e, <default>)` when the field has a default, else
//!   `COALESCE(e, <backfill>)` with `--backfill`;
//! - a new column: its `--backfill` literal when it is `NOT NULL` with no default; else it is left out
//!   of the column list, and SQLite writes its default or null.
//!
//! `id`, `_version`, `_seq` and `_doc` copy as they are. Every value goes through [`crate::sql::literal`].
//!
//! # `_doc`
//!
//! The table of a collection with search has the document key `_doc` ([`crate::DOC_COLUMN`]), its
//! `INTEGER PRIMARY KEY`, and `id` is `NOT NULL UNIQUE` (see [`crate::create_statements`]). The search
//! index refers to a row by `_doc`, so a rebuild must keep it. The rules of a rebuild:
//!
//! - When the old and the new table have `_doc`, the copy has `"_doc"`: each row keeps its key.
//! - When only the new table has it (search is added), the copy leaves it out and SQLite assigns it, in
//!   the order in which the copy reads the old rows.
//! - When only the old table has it (search is removed), the copy leaves it out. It is never a gone
//!   column: it needs no `--allow-drop` and is not in `loses_on_up` or `loses_on_down`.
//! - It is never a new column that a gone column may be renamed to, and never added in place.
//!
//! # `_seq`
//!
//! A table without `_seq` (made before part 2a) gets `ALTER TABLE ADD COLUMN "_seq" INTEGER NOT NULL
//! DEFAULT 0` and its index in place: its rows get 0. The down drops them by a rebuild.
//!
//! # The cast matrix
//!
//! The kinds come from the shape: `TEXT` with a `REFERENCES` is a relation, with
//! `CHECK (json_valid("c"))` json, with `CHECK ("c" IN ('a', ...))` an enum, else text; `INTEGER` with
//! `CHECK ("c" IN (0, 1))` is a bool, with the date range `CHECK ("c" BETWEEN -8640000000000000 AND
//! 8640000000000000)` a date, else an int (the canonical int has the range of JavaScript's safe
//! integers; a hand-written `INTEGER` with no check is an int too); `REAL` is a real. Any other
//! declared type is "other": a cast from or to it is `CAST` and lossy.
//!
//! | from \ to | text | int | date | real | bool | enum | json | relation |
//! |---|---|---|---|---|---|---|---|---|
//! | text | | CAST, lossy | CAST, lossy | CAST, lossy | != 0, lossy | copy, backfill | json_quote | copy |
//! | int | CAST | | copy | CAST, lossy | != 0, lossy | CAST, backfill | CAST | CAST |
//! | date | CAST | copy | | CAST | != 0, lossy | CAST, backfill | CAST | CAST |
//! | real | CAST, lossy | CAST, lossy | CAST, lossy | | != 0, lossy | CAST, lossy, backfill | CAST, lossy | CAST, lossy |
//! | bool | CAST | copy | copy | CAST | | CAST, backfill | CAST | CAST |
//! | enum | copy | CAST, lossy | CAST, lossy | CAST, lossy | != 0, lossy | | json_quote | copy |
//! | json | copy | CAST, lossy | CAST, lossy | CAST, lossy | != 0, lossy | copy, backfill | | copy |
//! | relation | copy | CAST, lossy | CAST, lossy | CAST, lossy | != 0, lossy | copy, backfill | json_quote | |
//!
//! - `CAST` is `CAST("c" AS <TEXT|INTEGER|REAL>)`. `!= 0` is `("c" != 0)` from a number and
//!   `(CAST("c" AS REAL) != 0)` from text. A null stays null in every cell.
//! - Lossy, because SQLite's conversion loses information for some values: int to real above 2^53 (a
//!   hand-written int column can hold one); real to text (SQLite writes 15 significant digits:
//!   `1.0000000000000002` becomes `1.0`); text to a number (`'abc'` becomes 0); any kind to bool
//!   (every value other than 0 becomes 1). A date is inside 2^53, so date to real is exact.
//! - To int or date: a converted value outside the range of the new column fails the column's
//!   `CHECK` when the migration runs, and the whole migration rolls back. The generator asks for no
//!   backfill there: int to date is a copy that keeps each value or fails, never one that changes a
//!   value (an int outside the date range must be changed by hand or by a hand-written migration
//!   first). This is the guard of a relation (below), not the backfill of an enum. Date to int is a
//!   copy: the date range is inside the int range.
//! - Text to json is `json_quote` (null stays null): every text becomes a JSON string, so no value is lost. Json to text
//!   keeps the JSON text (its down reads text that is valid JSON as JSON: see the down below). Bool to json gives `0` and `1`, which are JSON numbers.
//! - Any kind to relation copies or casts to text; a value that is not an `id` of the target fails the
//!   runner's `foreign_key_check`, which is the guard (and so for a new relation target).
//! - To an enum: the values outside the enum need `--backfill` (the `CASE` above).
//!
//! # The down section
//!
//! The down is planned by the same planner in the other direction: the current shape is the wanted
//! shape after `up`, the wanted shape is the old one, and its DDL is written from the old shape by
//! [`crate::create_from_shape`]. Its decisions are derived, never asked:
//!
//! - a rename reverses;
//! - what `up` added (a table, a column) the down drops, and lists in `loses_on_down`; what `up`
//!   dropped the down makes again, empty, or with null or the default;
//! - a cast reverses with the matrix; a lossy reverse cast is listed in `loses_on_down`. Where the
//!   up's conversion has an exact inverse that the matrix cell would not give, the down uses it: the
//!   down of text, enum or relation to json (`json_quote`) gives the string's text back
//!   (`CASE WHEN json_type(c) = 'text' THEN c ->> '$' ELSE c END`), and the down of json to text,
//!   enum or relation (a copy) copies the JSON text back (text that is not JSON becomes a JSON
//!   string). That down is lossy: text written after `up` that is valid JSON (`123`, `null`, `"q"`)
//!   becomes that JSON value, not a JSON string, so the down lists the field in `loses_on_down` and
//!   in `reads_json_on_down`, and the file says so in a comment. The test of every cast asserts the
//!   values after the down for every cell;
//! - a backfill reverses to nothing: a field that `up` made `NOT NULL` becomes nullable and keeps its values;
//! - where the down needs a value (a field becomes `NOT NULL` again, an enum loses the values that
//!   `up` added, a required field that `up` dropped comes back, a field becomes an enum again), it uses
//!   the old default of the field, and lists the field in `loses_on_down` when values are replaced.
//!
//! The migration has no down section ([`Down::Omitted`], with the reason in a comment of the file)
//! when the down needs a value and the field had no default, or when a table of the old shape has
//! something that [`crate::create_from_shape`] does not write (a generated column, a conflict or
//! `DEFERRABLE` clause). Text read from the old shape goes into a down's expressions only when it is
//! safe there: an old default only when it is one literal (a hand-written `DEFAULT "x"` is a column
//! name inside an expression), a declared type in `CAST` only when it is a type name of a STRICT table;
//! else the down is omitted. A migration with no down is valid (spec section 7).
//!
//! `loses_on_up` lists, as `table` or `table.column`, the tables and columns that `up` drops, and the
//! columns whose values a lossy cast or a backfill of an enum replaces, and the columns that become
//! `NOT NULL` with a default or a backfill for their nulls (a round trip cannot give the nulls back).
//! `loses_on_down` lists the same for the down.
//!
//! # Files
//!
//! A `file` column that a rename keeps (a field rename, a collection rename, or both) gets a move step, and a `file`
//! column that the plan drops (alone or with its table) or casts to another kind gets a free step, in `files_on_up`;
//! the down plan gives `files_on_down` the same way ([`crate::FileStep`]). A `yjs` column (its check is
//! [`yjs_check`]) that a rename keeps gets a move of its documents, one that the plan drops gets a drop of its
//! documents, and one that the plan adds to a table gets a new document id for each row and a make of the documents. A
//! type change to or from `yjs` is refused ([`GenerateError::YjsTypeChange`], Task 6 ruling I3d).
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{CollectionName, Field, FieldType, MAX_DATE, MAX_INT, PackageName, Schema, Value};

use crate::{
    compare::{Difference, compare},
    ddl::{
        DOC_COLUMN, DdlError, SEQ_COLUMN, addable_in_place, automatic, column_definition, column_definitions, create_table_statement,
        index_statement, index_statements, range_check, schema_field, schema_index, search_statements, seq_index_name, seq_index_statement,
        shape_column_addable, shape_column_definition, shape_index_statement, shape_table_statement, wanted_shape, yjs_check,
    },
    decisions::{Alternative, Decisions, Needed, Path, backfill_flag, rename_flag, value_text},
    file_steps::{FileField, FileStep},
    lex::{self, TokenKind},
    read::ShapeError,
    shape::{Column, IndexShape, ObjectKind, SchemaObject, SearchObject, Shape, Table, USERS_TABLE},
    sql::{LiteralError, ident, literal},
};

/// A migration as the generator writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// The statements of the up section, each with its `;`.
    pub up: Vec<String>,
    /// The down section.
    pub down: Down,
    /// The tables and columns (`table`, `table.column`) whose data `up` drops or replaces.
    pub loses_on_up: Vec<String>,
    /// The tables and columns whose data `down` drops or replaces.
    pub loses_on_down: Vec<String>,
    /// The columns (`table.column`) whose `down` reads text that is valid JSON as JSON (the down of
    /// json to text, enum or relation): text written after `up` such as `123` comes back as the
    /// number. Each is in `loses_on_down` too.
    pub reads_json_on_down: Vec<String>,
    /// The tables whose search index `up` fills: the migration reads every row of each.
    pub fills: Vec<String>,
    /// The tables whose search index `down` fills (the down of a change that removes or changes an index);
    /// empty when the down section is omitted.
    pub down_fills: Vec<String>,
    /// The file steps of `up`: the `file` fields whose references a rename moves or a drop frees.
    pub files_on_up: Vec<FileStep>,
    /// The file steps of `down`; empty when the down section is omitted.
    pub files_on_down: Vec<FileStep>,
}

/// The down section of a migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Down {
    /// The statements, each with its `;`.
    Statements(Vec<String>),
    /// No down section, and why.
    Omitted(String),
}

/// Why no migration was written.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GenerateError {
    /// Changes that need the developer's decision.
    #[error("the change needs a decision:{}", needed_lines(.0))]
    NeedsDecision(Vec<Needed>),
    /// A decision that names nothing that the change has.
    #[error("{flag} matches nothing: {reason}")]
    Unmatched {
        /// The flag.
        flag: String,
        /// Why it matches nothing.
        reason: String,
    },
    /// A rename to a name that the table or the database has already.
    #[error("{flag} cannot rename to {target}: {reason}")]
    RenameTargetExists {
        /// The flag.
        flag: String,
        /// The new path.
        target: Path,
        /// What has the name already.
        reason: String,
    },
    /// A backfill for a field whose rows need no value.
    #[error("{flag} is not needed: {reason}")]
    NotNeeded {
        /// The flag.
        flag: String,
        /// Why no row needs a value.
        reason: String,
    },
    /// A backfill value that the field cannot hold.
    #[error("{flag} does not fit the field: {reason}")]
    BackfillType {
        /// The flag.
        flag: String,
        /// Why the value does not fit.
        reason: String,
    },
    /// Two decisions for one path.
    #[error("{path} has two decisions: {first} and {second}")]
    TwoDecisions {
        /// The path.
        path: Path,
        /// The first flag.
        first: String,
        /// The second flag.
        second: String,
    },
    /// The package has views, triggers or virtual tables, which the schema cannot declare.
    #[error("the database has {}, which the schema does not declare; the generator never drops what it did not make: remove {} with a hand-written migration", objects_text(.0), if .0.len() == 1 { "it" } else { "them" })]
    ObjectsNotDeclared(Vec<SchemaObject>),
    /// The wanted shape of the schema cannot be made.
    #[error("cannot make the wanted shape of the schema")]
    Shape(#[source] ShapeError),
    /// The DDL of the migration cannot be written.
    #[error("cannot write the statements of the migration")]
    Ddl(#[source] DdlError),
    /// A type change to or from `yjs` (Task 6, ruling I3d): no conversion maps values to document ids or back.
    #[error("{path} changes its type from {from} to {to}: a field cannot change to or from yjs; drop the field and add it again")]
    YjsTypeChange {
        /// The field.
        path: Path,
        /// The old kind.
        from: String,
        /// The new kind.
        to: String,
    },
    /// A change of a column of `users` that an app migration cannot make: only a new extra field (and, with
    /// `--allow-drop`, a removed one) is a change of the app.
    #[error("users.ts: {reason}")]
    AppUsersChange {
        /// The field (the column of `users`); empty for a change that is in no column.
        field: String,
        /// What differs, and what to do.
        reason: String,
    },
    /// A backfill value or an enum value has no SQL literal.
    #[error("{flag}: the value cannot be written as SQL")]
    Literal {
        /// The flag, or the field of the enum.
        flag: String,
        /// Why.
        #[source]
        source: LiteralError,
    },
}

fn needed_lines(needed: &[Needed]) -> String {
    needed.iter().map(|needed| format!("\n  {needed}")).collect()
}

fn objects_text(objects: &[SchemaObject]) -> String {
    objects.iter().map(ToString::to_string).collect::<Vec<_>>().join(" and ")
}

/// The prefix of the temporary table of a rebuild. No table of a schema can start with `_`.
const TEMPORARY: &str = "_new_";

/// Writes the migration that takes the package's tables from `current` to `schema`, or `None` when
/// they agree. `current` is the shape of the database that every migration so far makes, for every
/// package; `schema` is the merged schema of core and the packages.
///
/// # Errors
///
/// [`GenerateError::NeedsDecision`] with every change that needs a flag; an error that names a decision
/// that matches nothing, does not fit, or conflicts with another; [`GenerateError::ObjectsNotDeclared`]
/// for a view, trigger or virtual table of the package; and a schema whose DDL cannot be made.
pub fn generate(
    current: &Shape,
    schema: &Schema,
    package: &PackageName,
    decisions: &Decisions,
) -> Result<Option<Migration>, GenerateError> {
    generate_part(&current.for_package(schema, package), schema, package, decisions)
}

/// As [`generate`], with `current` already the package's part of the current shape: the tables and
/// objects that the caller gives to the package.
///
/// [`Shape::for_package`] gives a table to a package through the schema's collections, so a table
/// of a package whose schema declares no collection goes to core, and [`generate`] cannot drop the
/// last collection of a package. A caller that knows which tables the package's own migrations made
/// gives them here; a table of the part that the schema does not want is then dropped (with
/// `--allow-drop`).
///
/// # Errors
///
/// As [`generate`].
pub fn generate_part(
    current: &Shape,
    schema: &Schema,
    package: &PackageName,
    decisions: &Decisions,
) -> Result<Option<Migration>, GenerateError> {
    let wanted = wanted_shape(schema).map_err(GenerateError::Shape)?.for_package(schema, package);
    if !current.objects.is_empty() {
        return Err(GenerateError::ObjectsNotDeclared(current.objects.clone()));
    }
    let names = Names(package);
    let choices = resolve(decisions, current, &wanted, schema, &names)?;
    if compare(current, &wanted).is_empty() {
        // A decision for a change that does not exist matches nothing.
        choices.check_used(&Used::default())?;
        tracing::debug!(package = %package, tables = wanted.tables.len(), "no change");
        return Ok(None);
    }
    let forward = Planner::plan(current, &wanted, &choices, &names, &Source::Schema(schema))?;
    choices.check_used(&forward.used)?;
    if !forward.needed.is_empty() {
        return Err(GenerateError::NeedsDecision(forward.needed));
    }
    let up = emit(&forward, &Source::Schema(schema)).map_err(GenerateError::Ddl)?;
    let old = Source::Shape(current);
    let backward = Planner::plan(&wanted, current, &choices.reversed(), &names, &old)?;
    let (down, loses_on_down, reads_json_on_down, down_fills, files_on_down) = if backward.needed.is_empty() {
        match emit(&backward, &old) {
            Ok(statements) => {
                let down_fills = backward.fills();
                (Down::Statements(statements), backward.loses, backward.reads_json, down_fills, backward.files)
            }
            Err(DdlError::NotWritable { table, reason }) => (
                Down::Omitted(format!("the down cannot write the table {table} as it was: {reason}")),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
            Err(error) => return Err(GenerateError::Ddl(error)),
        }
    } else {
        let reason = backward.needed.iter().map(|needed| needed.reason.clone()).collect::<Vec<_>>().join("; ");
        (Down::Omitted(reason), Vec::new(), Vec::new(), Vec::new(), Vec::new())
    };
    tracing::debug!(
        package = %package,
        created = forward.creates.len(),
        changed = forward.ops.len(),
        dropped = forward.drops.len(),
        up = up.len(),
        down = match &down { Down::Statements(statements) => statements.len(), Down::Omitted(_) => 0 },
        "generated a migration"
    );
    let fills = forward.fills();
    Ok(Some(Migration {
        up,
        down,
        loses_on_up: forward.loses,
        loses_on_down,
        reads_json_on_down,
        fills,
        down_fills,
        files_on_up: forward.files,
        files_on_down,
    }))
}

/// Writes the next migration of the app (`<app>/migrations`) from `current`, the shape that every migration so far
/// makes, and `schema`, whose `users` has the extra fields of `users.ts`. A column of `users` that the schema no longer
/// has (a removed extra field) needs `--allow-drop users.<field>`: `ALTER TABLE "users" DROP COLUMN` in the up, and
/// `ALTER TABLE "users" ADD COLUMN` with its old definition in the down. Then `ALTER TABLE "users" ADD COLUMN` for each
/// extra field that the table does not have, and `ALTER TABLE "users" DROP COLUMN` in its down. Each group is in name
/// order, and the down is in the reverse order of the up. `None` when `users` agrees. It never rebuilds `users`: a
/// rebuild drops the auth triggers of the table and each column that it does not copy.
///
/// # Errors
///
/// [`GenerateError::NeedsDecision`] for a removed field with no `--allow-drop`; [`GenerateError::AppUsersChange`] for any
/// other difference of `users` (a field whose type, default, `required` or check changes: drop the field and add a new
/// one); [`GenerateError::Unmatched`] for a rename; an error of a decision that matches nothing; and a schema whose DDL
/// cannot be made.
pub fn generate_app_users(current: &Shape, schema: &Schema, decisions: &Decisions) -> Result<Option<Migration>, GenerateError> {
    let wanted = wanted_shape(schema).map_err(GenerateError::Shape)?;
    let (current, wanted) = (current.users_table(), wanted.users_table());
    if let Some((from, to)) = decisions.renames.first() {
        return Err(GenerateError::Unmatched {
            flag: rename_flag(from, to),
            reason: "the app's migrations do not rename a field of users: drop the field and add a new one".into(),
        });
    }
    let app = PackageName::app();
    let names = Names(&app);
    let choices = resolve(decisions, &current, &wanted, schema, &names)?;
    let allowed = |column: &str| {
        choices.explicit.as_ref().is_some_and(|explicit| explicit.drop_columns.contains(&(USERS_TABLE.to_string(), column.to_string())))
    };
    let (mut added, mut dropped, mut needed) = (Vec::new(), Vec::new(), Vec::new());
    for difference in compare(&current, &wanted) {
        let change = |field: &str, reason: String| GenerateError::AppUsersChange { field: field.to_string(), reason };
        match &difference {
            Difference::ColumnMissing { column, .. } if schema.app_user_fields().contains(column) => added.push(column.clone()),
            // Every built-in column is in the schema, so a column that the schema does not declare is a removed extra field.
            Difference::ColumnExtra { column, .. } if allowed(column) => dropped.push(column.clone()),
            Difference::ColumnExtra { column, .. } => {
                let path = names.path(USERS_TABLE, Some(column));
                let alternatives = vec![Alternative {
                    flags: vec![format!("--allow-drop {path}")],
                    explanation: format!("the field {path} is removed with its values"),
                }];
                needed.push(Needed { path, reason: "users.ts no longer has this field".into(), alternatives });
            }
            Difference::ColumnChanged { column, .. } => {
                return Err(change(
                    column,
                    format!("{difference}; the app's migrations do not change a field of users: drop the field and add a new one"),
                ));
            }
            Difference::ColumnMissing { column, .. } => return Err(change(column, difference.to_string())),
            _ => return Err(change("", difference.to_string())),
        }
    }
    if !needed.is_empty() {
        return Err(GenerateError::NeedsDecision(needed));
    }
    choices.check_used(&Used::default())?;
    if added.is_empty() && dropped.is_empty() {
        return Ok(None);
    }
    added.sort();
    dropped.sort();
    let mut up = Vec::new();
    let mut down = Vec::new();
    let mut loses_on_up = Vec::new();
    let mut loses_on_down = Vec::new();
    let mut files_on_up = Vec::new();
    let mut files_on_down = Vec::new();
    let mut omitted = None;
    for column in &dropped {
        let old = current.tables.get(USERS_TABLE).and_then(|table| table.column(column)).ok_or_else(|| GenerateError::AppUsersChange {
            field: column.clone(),
            reason: format!("the table users has no column {column}"),
        })?;
        up.push(format!("ALTER TABLE {} DROP COLUMN {};", ident(USERS_TABLE), ident(column)));
        loses_on_up.push(format!("{USERS_TABLE}.{column}"));
        if is_file_column(old)
            && let Some(file_field) = names.file_field(USERS_TABLE, column)
        {
            files_on_up.push(FileStep::Free(file_field));
        }
        if !shape_column_addable(old) {
            omitted.get_or_insert_with(|| format!("the column users.{column} cannot be added back with ALTER TABLE ADD COLUMN"));
            continue;
        }
        let definition = shape_column_definition(USERS_TABLE, old, false).map_err(GenerateError::Ddl)?;
        down.push(format!("ALTER TABLE {} ADD COLUMN {definition};", ident(USERS_TABLE)));
    }
    for column in &added {
        let field = schema_field(schema, USERS_TABLE, column).ok_or_else(|| GenerateError::AppUsersChange {
            field: column.clone(),
            reason: format!("the schema has no field {column} of users"),
        })?;
        let definition = column_definition(USERS_TABLE, column, field).map_err(GenerateError::Ddl)?;
        up.push(format!("ALTER TABLE {} ADD COLUMN {definition};", ident(USERS_TABLE)));
        loses_on_down.push(format!("{USERS_TABLE}.{column}"));
        if let (FieldType::File(_), Some(file_field)) = (&field.field_type, names.file_field(USERS_TABLE, column)) {
            files_on_down.push(FileStep::Free(file_field));
        }
    }
    // The down undoes the up in the reverse order: the added columns go first, then the dropped ones come back.
    let mut statements: Vec<String> =
        added.iter().rev().map(|column| format!("ALTER TABLE {} DROP COLUMN {};", ident(USERS_TABLE), ident(column))).collect();
    down.reverse();
    statements.extend(down);
    tracing::debug!(added = added.len(), dropped = dropped.len(), "generated a migration of the app");
    Ok(Some(Migration {
        up,
        down: omitted.map_or(Down::Statements(statements), Down::Omitted),
        loses_on_up,
        loses_on_down,
        reads_json_on_down: Vec::new(),
        fills: Vec::new(),
        down_fills: Vec::new(),
        files_on_up,
        files_on_down,
    }))
}

/// Maps the short names of decisions to the tables of the package. The app's tables are built-in tables (`users`), so
/// its names are those of the built-in package.
struct Names<'a>(&'a PackageName);

impl Names<'_> {
    /// True when the tables have no package prefix: the built-in package and the app.
    fn unprefixed(&self) -> bool {
        self.0.is_builtin() || self.0.is_app()
    }

    fn table(&self, collection: &str) -> String {
        if self.unprefixed() { collection.to_string() } else { format!("{}_{collection}", self.0) }
    }

    fn path(&self, table: &str, column: Option<&str>) -> Path {
        let prefix = format!("{}_", self.0);
        let collection = if self.unprefixed() { table } else { table.strip_prefix(&prefix).unwrap_or(table) };
        Path { collection: collection.to_string(), field: column.map(str::to_string) }
    }

    /// The `file` field of a column, by the collection address that the references of files use.
    fn file_field(&self, table: &str, column: &str) -> Option<FileField> {
        // No collection name is made of the app: its tables are built-in collections.
        let owner = if self.0.is_app() { PackageName::builtin() } else { self.0.clone() };
        let collection = CollectionName::new(&owner, &self.path(table, None).collection).ok()?;
        Some(FileField { collection, field: column.to_string() })
    }
}

/// A table and a column.
type Key = (String, String);

/// The decisions in table and column names, checked against the shapes.
#[derive(Default)]
struct Choices {
    /// Old table to new table.
    table_renames: BTreeMap<String, String>,
    /// (New table, new column) to old column.
    column_renames: BTreeMap<Key, String>,
    /// The developer's decisions; `None` derives every decision (the down).
    explicit: Option<Explicit>,
}

#[derive(Default)]
struct Explicit {
    drop_tables: BTreeSet<String>,
    /// (Old table, old column).
    drop_columns: BTreeSet<Key>,
    /// (New table, column) to the SQL literal.
    backfill: BTreeMap<Key, String>,
    allow_cast: BTreeSet<Key>,
    allow_lossy: BTreeSet<Key>,
    /// The flag text and path of each backfill, cast and lossy decision, for the errors.
    flags: BTreeMap<(&'static str, Key), (String, Path)>,
}

/// The backfill, cast and lossy decisions that the plan used.
#[derive(Default)]
struct Used {
    backfill: BTreeSet<Key>,
    cast: BTreeSet<Key>,
    lossy: BTreeSet<Key>,
}

impl Choices {
    fn check_used(&self, used: &Used) -> Result<(), GenerateError> {
        let Some(explicit) = &self.explicit else { return Ok(()) };
        for ((kind, key), (flag, path)) in &explicit.flags {
            let (flag, path) = (flag.clone(), path);
            match *kind {
                "backfill" if !used.backfill.contains(key) => {
                    return Err(GenerateError::NotNeeded { flag, reason: format!("no row of {path} needs a value") });
                }
                "cast" if !used.cast.contains(key) => {
                    return Err(GenerateError::Unmatched { flag, reason: format!("the type of {path} does not change") });
                }
                "lossy" if !used.lossy.contains(key) => {
                    return Err(GenerateError::Unmatched { flag, reason: format!("the change of {path} loses no value") });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The choices of the down: the renames reversed, every other decision derived.
    fn reversed(&self) -> Choices {
        let table_renames: BTreeMap<String, String> = self.table_renames.iter().map(|(old, new)| (new.clone(), old.clone())).collect();
        let column_renames = self
            .column_renames
            .iter()
            .map(|((new_table, new_column), old_column)| {
                let old_table = table_renames.get(new_table).unwrap_or(new_table).clone();
                ((old_table, old_column.clone()), new_column.clone())
            })
            .collect();
        Choices { table_renames, column_renames, explicit: None }
    }
}

/// Checks the developer's decisions against the shapes and the schema, and puts them in table and column names.
fn resolve(decisions: &Decisions, current: &Shape, wanted: &Shape, schema: &Schema, names: &Names<'_>) -> Result<Choices, GenerateError> {
    let mut claimed: BTreeMap<Path, String> = BTreeMap::new();
    let mut claim = |path: &Path, flag: &str| match claimed.get(path) {
        Some(first) => Err(GenerateError::TwoDecisions { path: path.clone(), first: first.clone(), second: flag.to_string() }),
        None => {
            claimed.insert(path.clone(), flag.to_string());
            Ok(())
        }
    };
    for (from, to) in &decisions.renames {
        let flag = rename_flag(from, to);
        claim(from, &flag)?;
        claim(to, &flag)?;
    }
    for path in &decisions.allow_drop {
        claim(path, &format!("--allow-drop {path}"))?;
    }

    let unmatched = |flag: &str, reason: String| GenerateError::Unmatched { flag: flag.to_string(), reason };
    let mut choices = Choices::default();
    let mut explicit = Explicit::default();
    for (from, to) in decisions.renames.iter().filter(|(from, _)| from.field.is_none()) {
        let flag = rename_flag(from, to);
        let (old, new) = (names.table(&from.collection), names.table(&to.collection));
        if !current.tables.contains_key(&old) {
            return Err(unmatched(&flag, format!("the database has no table {old}")));
        }
        if wanted.tables.contains_key(&old) {
            return Err(unmatched(&flag, format!("the schema still has the collection {from}")));
        }
        if current.tables.contains_key(&new) {
            return Err(GenerateError::RenameTargetExists {
                flag,
                target: to.clone(),
                reason: format!("the database has the table {new} already"),
            });
        }
        if !wanted.tables.contains_key(&new) {
            return Err(unmatched(&flag, format!("the schema has no collection {to}")));
        }
        choices.table_renames.insert(old, new);
    }
    for (from, to) in decisions.renames.iter() {
        let (Some(old_column), Some(new_column)) = (&from.field, &to.field) else { continue };
        let flag = rename_flag(from, to);
        let (old, new) = (names.table(&from.collection), names.table(&to.collection));
        let Some(current_table) = current.tables.get(&old) else {
            return Err(unmatched(&flag, format!("the database has no table {old}")));
        };
        let paired = if old == new { wanted.tables.contains_key(&new) } else { choices.table_renames.get(&old) == Some(&new) };
        let wanted_table = wanted.tables.get(&new).filter(|_| paired).ok_or_else(|| {
            if old == new {
                unmatched(
                    &flag,
                    format!("the schema has no collection {}; name the new field by the new name of its collection", to.collection),
                )
            } else {
                unmatched(&flag, format!("the collection {} does not become {}; rename the collection too", from.collection, to.collection))
            }
        })?;
        if current_table.column(old_column).is_none() {
            return Err(unmatched(&flag, format!("the table {old} has no column {old_column}")));
        }
        if wanted_table.column(old_column).is_some() {
            return Err(unmatched(&flag, format!("the schema still has the field {from}")));
        }
        if current_table.column(new_column).is_some() {
            return Err(GenerateError::RenameTargetExists {
                flag,
                target: to.clone(),
                reason: format!("the table {old} has that column already"),
            });
        }
        if wanted_table.column(new_column).is_none() {
            return Err(unmatched(&flag, format!("the schema has no field {to}")));
        }
        choices.column_renames.insert((new, new_column.clone()), old_column.clone());
    }
    for path in &decisions.allow_drop {
        let flag = format!("--allow-drop {path}");
        let table = names.table(&path.collection);
        let Some(current_table) = current.tables.get(&table) else {
            return Err(unmatched(&flag, format!("the database has no table {table}")));
        };
        match &path.field {
            None if wanted.tables.contains_key(&table) => {
                return Err(unmatched(&flag, format!("the schema still has the collection {path}")));
            }
            None => {
                explicit.drop_tables.insert(table);
            }
            Some(column) => {
                let new = choices.table_renames.get(&table).unwrap_or(&table);
                let Some(wanted_table) = wanted.tables.get(new) else {
                    return Err(unmatched(
                        &flag,
                        format!("the schema no longer has the collection {}: drop the collection", path.collection),
                    ));
                };
                if current_table.column(column).is_none() {
                    return Err(unmatched(&flag, format!("the table {table} has no column {column}")));
                }
                if wanted_table.column(column).is_some() {
                    return Err(unmatched(&flag, format!("the schema still has the field {path}")));
                }
                explicit.drop_columns.insert((table, column.clone()));
            }
        }
    }
    for (path, value) in &decisions.backfill {
        let flag = backfill_flag(path, &value_text(value));
        let (table, column) = (names.table(&path.collection), path.field.clone().unwrap_or_default());
        let field = schema_field(schema, &table, &column).ok_or_else(|| unmatched(&flag, format!("the schema has no field {path}")))?;
        let value = backfill_value(field, value).map_err(|reason| GenerateError::BackfillType { flag: flag.clone(), reason })?;
        let sql = literal(&value).map_err(|source| GenerateError::Literal { flag: flag.clone(), source })?;
        let key = (table, column);
        explicit.backfill.insert(key.clone(), sql);
        explicit.flags.insert(("backfill", key), (flag, path.clone()));
    }
    for (kind, paths) in [("cast", &decisions.allow_cast), ("lossy", &decisions.allow_lossy)] {
        for path in paths {
            let key = (names.table(&path.collection), path.field.clone().unwrap_or_default());
            let flag = format!("--allow-{} {path}", if kind == "cast" { "cast" } else { "lossy" });
            if kind == "cast" { &mut explicit.allow_cast } else { &mut explicit.allow_lossy }.insert(key.clone());
            explicit.flags.insert((kind, key), (flag, path.clone()));
        }
    }
    choices.explicit = Some(explicit);
    Ok(choices)
}

/// The backfill value as the field stores it, or why the field cannot hold it.
fn backfill_value(field: &Field, value: &Value) -> Result<Value, String> {
    let shown = value_text(value);
    let wrong = || format!("the value {shown} is not a value of type {}", field.field_type.name());
    match (&field.field_type, value) {
        (_, Value::Null | Value::Json(serde_json::Value::Null)) => Err("a backfill cannot be null".into()),
        // One value for each row would give all the rows one document; the migration gives each row its own.
        (FieldType::Yjs(_), _) => Err("a yjs field is not backfilled: the migration gives each row its own document".into()),
        (FieldType::Text | FieldType::Relation { .. } | FieldType::File(_), Value::Text(_))
        | (FieldType::Real, Value::Real(_))
        | (FieldType::Bool, Value::Bool(_)) => Ok(value.clone()),
        (FieldType::Enum(values), Value::Text(text)) if values.contains(text) => Ok(value.clone()),
        (FieldType::Enum(_), Value::Text(_)) => Err(format!("the value {shown} is not one of the enum values")),
        (FieldType::Int, Value::Int(int)) if (-MAX_INT..=MAX_INT).contains(int) => Ok(value.clone()),
        (FieldType::Date, Value::Int(ms)) if (-MAX_DATE..=MAX_DATE).contains(ms) => Ok(value.clone()),
        (FieldType::Real, Value::Int(int)) => int.to_string().parse::<f64>().map(Value::Real).map_err(|_| wrong()),
        (FieldType::Json, _) => ferrobase_json::from_str(&shown).map(Value::Json).map_err(|_| wrong()),
        _ => Err(wrong()),
    }
}

/// Where the DDL of the wanted tables comes from: the schema (up) or the old shape (down).
enum Source<'a> {
    Schema(&'a Schema),
    Shape(&'a Shape),
}

impl Source<'_> {
    fn shape_table<'s>(shape: &'s Shape, table: &str) -> Result<&'s Table, DdlError> {
        shape.tables.get(table).ok_or_else(|| DdlError::NoTable { table: table.to_string() })
    }

    fn create(&self, table: &str, physical: &str) -> Result<String, DdlError> {
        match self {
            Source::Schema(schema) => create_table_statement(schema, table, physical),
            Source::Shape(shape) => shape_table_statement(table, physical, Source::shape_table(shape, table)?),
        }
    }

    fn indexes(&self, table: &str) -> Result<Vec<String>, DdlError> {
        match self {
            Source::Schema(schema) => index_statements(schema, table),
            Source::Shape(shape) => {
                Ok(Source::shape_table(shape, table)?.indexes.iter().filter_map(|index| shape_index_statement(table, index)).collect())
            }
        }
    }

    fn column(&self, table: &str, column: &str) -> Result<String, DdlError> {
        let missing = || DdlError::NotWritable { table: table.to_string(), reason: format!("the table has no column {column}") };
        match self {
            Source::Schema(schema) => {
                column_definitions(schema, table)?.into_iter().find(|(name, _)| name == column).map(|(_, sql)| sql).ok_or_else(missing)
            }
            Source::Shape(shape) => {
                shape_column_definition(table, Source::shape_table(shape, table)?.column(column).ok_or_else(missing)?, false)
            }
        }
    }

    fn index(&self, table: &str, index: &IndexShape) -> Result<String, DdlError> {
        let missing = || DdlError::NotWritable { table: table.to_string(), reason: format!("the table has no {index}") };
        match self {
            Source::Schema(_) if index.name == seq_index_name(table) => Ok(seq_index_statement(table)),
            Source::Schema(schema) => {
                schema_index(schema, table, &index.columns, index.unique).map(|i| index_statement(table, i)).ok_or_else(missing)
            }
            Source::Shape(_) => shape_index_statement(table, index).ok_or_else(missing),
        }
    }

    /// The statements that make the search objects of `table`: the virtual table, the fill when `fill`, the triggers.
    /// From the schema: `engine().objects(..).create`. From a shape: the stored SQL of `Table.search`, each with `;`.
    fn search_create(&self, table: &str, fill: bool) -> Result<Vec<String>, DdlError> {
        let (virtual_tables, triggers): (Vec<String>, Vec<String>) = match self {
            Source::Schema(schema) => {
                // The virtual table first, then the triggers.
                let mut statements = search_statements(schema, table)?;
                let triggers = if statements.is_empty() { Vec::new() } else { statements.split_off(1) };
                (statements, triggers)
            }
            Source::Shape(shape) => {
                let search = &Source::shape_table(shape, table)?.search;
                let sql = |kind: ObjectKind| search.iter().filter(move |o| o.kind == kind).map(|o| format!("{};", o.sql));
                (sql(ObjectKind::VirtualTable).collect(), sql(ObjectKind::Trigger).collect())
            }
        };
        let mut statements = virtual_tables;
        if fill && !statements.is_empty() {
            statements.push(ferrobase_data::engine().names(table).fill);
        }
        statements.extend(triggers);
        Ok(statements)
    }

    fn addable(&self, table: &str, column: &Column) -> bool {
        match self {
            Source::Schema(schema) => match column.name.as_str() {
                // System columns with a default.
                "_version" | SEQ_COLUMN => true,
                // `_doc` is the primary key, which `ADD COLUMN` cannot add.
                "id" | DOC_COLUMN => false,
                // A `yjs` column is filled by a rebuild: each row needs its own document id.
                name => schema_field(schema, table, name).is_some_and(|field| addable_in_place(field) && !is_yjs(field)),
            },
            // The down of a drop of a `yjs` field adds it again by a rebuild too.
            Source::Shape(_) => shape_column_addable(column) && Kind::of(column) != Kind::Yjs,
        }
    }
}

fn is_yjs(field: &Field) -> bool {
    matches!(field.field_type, FieldType::Yjs(_))
}

/// The SQL of a new document id for each row of a rebuild that adds a `yjs` column (controller ruling, 2026-12-22): 26
/// characters of the ULID alphabet with a first character of `0`, of 100 random bits. A constant text.
const NEW_DOCUMENT_ID: &str = "'0' || substr(hex(randomblob(13)), 1, 25)";

/// The statements that remove the old search objects of a table and that make the new ones, each with its `;`.
#[derive(Default)]
struct SearchChange {
    drop: Vec<String>,
    create: Vec<String>,
}

/// One table's change.
enum TableOp {
    InPlace { table: String, drop_indexes: Vec<String>, add_columns: Vec<String>, create_indexes: Vec<IndexShape>, search: SearchChange },
    Rebuild { old: String, new: String, copies: Vec<(String, String)>, search: SearchChange },
}

/// The statements that drop the search objects of a table of the current shape: each trigger in name
/// order, then the virtual table (the triggers before the virtual table, always: F9).
fn search_drop(table: &Table) -> Vec<String> {
    let of = |kind: ObjectKind| table.search.iter().filter(move |o| o.kind == kind);
    let mut triggers: Vec<&SearchObject> = of(ObjectKind::Trigger).collect();
    triggers.sort_by(|a, b| a.name.cmp(&b.name));
    let triggers = triggers.into_iter().map(|o| format!("DROP TRIGGER {};", ident(&o.name)));
    triggers.chain(of(ObjectKind::VirtualTable).map(|o| format!("DROP TABLE {};", ident(&o.name)))).collect()
}

#[derive(Default)]
struct Plan {
    creates: Vec<String>,
    ops: Vec<TableOp>,
    /// The dropped tables, each with the statements that drop its search objects.
    drops: Vec<(String, Vec<String>)>,
    loses: Vec<String>,
    /// The columns whose conversion reads text that is valid JSON as JSON.
    reads_json: Vec<String>,
    needed: Vec<Needed>,
    used: Used,
    /// The `file` columns whose references the plan moves (a rename) or frees (a drop, a cast to another kind).
    files: Vec<FileStep>,
}

impl Plan {
    /// The tables whose search index the plan fills: each op that makes the objects again (a new table
    /// has no fill), in the order of the ops.
    fn fills(&self) -> Vec<String> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                TableOp::InPlace { table, search, .. } | TableOp::Rebuild { new: table, search, .. } => {
                    (!search.create.is_empty()).then(|| table.clone())
                }
            })
            .collect()
    }
}

/// True when the column is the column of a `file` field: `TEXT` with the check `length(<column>) = 26`.
pub(crate) fn is_file_column(column: &Column) -> bool {
    Kind::of(column) == Kind::File
}

/// True when the column is the column of a `yjs` field: `TEXT` with the check of a document id ([`yjs_check`]).
pub(crate) fn is_yjs_column(column: &Column) -> bool {
    Kind::of(column) == Kind::Yjs
}

/// The kind of a column, as the cast matrix sees it (see the module documentation).
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Text,
    Int,
    Date,
    Real,
    Bool,
    Enum(Vec<String>),
    Json,
    Relation,
    File,
    Yjs,
    Other(String),
}

impl Kind {
    fn of(column: &Column) -> Kind {
        let name = ident(&column.name);
        let check = column.check.as_ref().map(|check| check.text.as_str());
        let is = |text: String| check.is_some() && lex::normalize(&text).ok().as_deref() == check;
        match column.sql_type.as_str() {
            "TEXT" if column.references.is_some() => Kind::Relation,
            "TEXT" if is(format!("json_valid({name})")) => Kind::Json,
            "TEXT" if is(format!("length({name}) = 26")) => Kind::File,
            "TEXT" if is(yjs_check(&name)) => Kind::Yjs,
            "TEXT" => check.and_then(|check| enum_values(check, &column.name)).map_or(Kind::Text, Kind::Enum),
            "INTEGER" if is(format!("{name} IN (0, 1)")) => Kind::Bool,
            "INTEGER" if is(range_check(&name, MAX_DATE)) => Kind::Date,
            "INTEGER" => Kind::Int,
            "REAL" => Kind::Real,
            other => Kind::Other(other.to_string()),
        }
    }

    fn name(&self) -> &str {
        match self {
            Kind::Text => "text",
            Kind::Int => "int",
            Kind::Date => "date",
            Kind::Real => "real",
            Kind::Bool => "bool",
            Kind::Enum(_) => "enum",
            Kind::Json => "json",
            Kind::Relation => "relation",
            Kind::File => "file",
            Kind::Yjs => "yjs",
            Kind::Other(sql_type) => sql_type,
        }
    }

    fn same(&self, other: &Kind) -> bool {
        match (self, other) {
            (Kind::Enum(_), Kind::Enum(_)) => true,
            _ => self == other,
        }
    }
}

/// The type names of a STRICT table: the declared types that a `CAST` may name.
const STRICT_TYPES: [&str; 6] = ["INT", "INTEGER", "REAL", "TEXT", "BLOB", "ANY"];

/// True for a default in normal form that is one literal value: a string, a number with an optional
/// sign, `NULL`, `TRUE` or `FALSE`.
fn one_literal(text: &str) -> bool {
    let Ok(tokens) = lex::tokenize(text) else { return false };
    match tokens.as_slice() {
        [one] => matches!(one.kind, TokenKind::Str | TokenKind::Num) || ["NULL", "TRUE", "FALSE"].iter().any(|word| one.is_word(word)),
        [sign, number] => sign.kind == TokenKind::Op && matches!(sign.text, "-" | "+") && number.kind == TokenKind::Num,
        _ => false,
    }
}

/// The values of a check `"c" IN ('a', 'b')` on the column `column`.
fn enum_values(check: &str, column: &str) -> Option<Vec<String>> {
    let tokens = lex::tokenize(check).ok()?;
    let [first, keyword, open, values @ .., close] = tokens.as_slice() else { return None };
    if first.name().as_deref() != Some(column)
        || !keyword.is_word("IN")
        || open.kind != TokenKind::LParen
        || close.kind != TokenKind::RParen
    {
        return None;
    }
    let mut out = Vec::new();
    for (index, token) in values.iter().enumerate() {
        match (index % 2, token.kind) {
            (0, TokenKind::Str) => out.push(token.text[1..token.text.len() - 1].replace("''", "'")),
            (1, TokenKind::Comma) => {}
            _ => return None,
        }
    }
    (!out.is_empty() && values.len() % 2 == 1).then_some(out)
}

/// The expression that converts `column` (quoted) from one kind to another, and whether it can lose values.
fn conversion(from: &Kind, to: &Kind, column: &str) -> (String, bool) {
    use Kind::{Bool, Date, Enum, File, Int, Json, Other, Real, Relation, Text, Yjs};
    let cast = |sql_type: &str| format!("CAST({column} AS {sql_type})");
    let copy = column.to_string();
    // json_quote(NULL) is the text 'null': null stays null.
    let quote = format!("CASE WHEN {column} IS NULL THEN NULL ELSE json_quote({column}) END");
    match (from, to) {
        (Yjs, Yjs) => (copy, false),
        // `Planner::convert` refuses a type change to or from `yjs` before it asks for a conversion (ruling I3d); a
        // document id in no document row would be a stray value, so the column would start null.
        (Yjs, _) | (_, Yjs) => ("NULL".to_string(), true),
        // A file id with no reference in the tables of files would be a stray value that frees or shows another
        // user's file (plan ruling 4), so the new column starts null.
        (File, File) => (copy, false),
        (_, File) => ("NULL".to_string(), true),
        (_, Other(sql_type)) if sql_type.is_empty() => (copy, true),
        (_, Other(sql_type)) => (cast(sql_type), true),
        (Int | Date | Real, Bool) => (format!("({column} != 0)"), true),
        (_, Bool) => (format!("(CAST({column} AS REAL) != 0)"), true),
        // An integer kind into an integer kind keeps each value, or fails the CHECK of the new range.
        (Bool | Date, Int) | (Bool | Int, Date) => (copy, false),
        (_, Int | Date) => (cast("INTEGER"), true),
        // A date is inside 2^53, so a real holds it exactly.
        (Bool | Date, Real) => (cast("REAL"), false),
        (_, Real) => (cast("REAL"), true),
        (Int | Date | Bool, Text | Enum(_) | Json | Relation) => (cast("TEXT"), false),
        (Real, Text | Enum(_) | Json | Relation) => (cast("TEXT"), true),
        (Text | Enum(_) | Relation | File, Json) => (quote, false),
        (Other(_), Json) => (quote, true),
        (Other(_), _) => (cast("TEXT"), true),
        // Json to json is the same kind, which needs no conversion.
        (Text | Enum(_) | Json | Relation | File, Text | Enum(_) | Json | Relation) => (copy, false),
    }
}

/// The conversion of a down that inverts the up's conversion exactly, for the cells where the matrix
/// would not, and whether it reads text that is valid JSON as JSON. The up of text, enum or relation
/// to json quoted each value as a JSON string, so the down gives the string's text back (`->>`); a
/// JSON value written after the up that is not a string keeps its text. The up of json to text, enum
/// or relation copied the JSON text, so the down copies it back; text written after the up that is not
/// JSON becomes a JSON string, and text that is valid JSON (`123`, `null`, `"q"`) becomes that JSON
/// value, not a string: the caller lists the column as lost and as read as JSON.
fn inverse(from: &Kind, to: &Kind, column: &str) -> Option<(String, bool)> {
    use Kind::{Enum, File, Json, Relation, Text};
    match (from, to) {
        (Json, Text | Enum(_) | Relation) => {
            Some((format!("CASE WHEN json_type({column}) = 'text' THEN {column} ->> '$' ELSE {column} END"), false))
        }
        (Text | Enum(_) | Relation | File, Json) => Some((
            format!("CASE WHEN {column} IS NULL THEN NULL WHEN json_valid({column}) THEN {column} ELSE json_quote({column}) END"),
            true,
        )),
        _ => None,
    }
}

/// Why a column needs a value that the developer gives (up) or that the old default gives (down).
#[derive(Clone, Copy)]
enum Why {
    NewRequired,
    BecomesRequired,
    EnumLoses,
    BecomesEnum,
}

impl Why {
    fn asked(self) -> &'static str {
        match self {
            Why::NewRequired => "the new field is required and has no default, so the existing rows need a value",
            Why::BecomesRequired => "the field becomes required and has no default, so the rows that hold null need a value",
            Why::EnumLoses => "the enum loses values, so the rows that hold them need a value",
            Why::BecomesEnum => "the field becomes an enum, so the rows that hold other values need a value",
        }
    }

    fn derived(self, path: &Path) -> String {
        match self {
            Why::NewRequired => {
                format!("the down would add the required field {path} again, and it has no default to put in the existing rows")
            }
            Why::BecomesRequired => {
                format!("the down would make {path} required again, and it has no default to put in the rows that hold null")
            }
            Why::EnumLoses => {
                format!("the down would remove values of the enum {path}, and the field has no default to put in the rows that hold them")
            }
            Why::BecomesEnum => {
                format!("the down would make {path} an enum again, and it has no default to put in the rows that hold other values")
            }
        }
    }
}

struct Planner<'a> {
    names: &'a Names<'a>,
    choices: &'a Choices,
    source: &'a Source<'a>,
    plan: Plan,
}

impl Planner<'_> {
    fn plan(current: &Shape, wanted: &Shape, choices: &Choices, names: &Names<'_>, source: &Source<'_>) -> Result<Plan, GenerateError> {
        let mut planner = Planner { names, choices, source, plan: Plan::default() };
        let targets: BTreeMap<&str, &str> = choices.table_renames.iter().map(|(old, new)| (new.as_str(), old.as_str())).collect();
        planner.plan.creates =
            wanted.tables.keys().filter(|t| !current.tables.contains_key(*t) && !targets.contains_key(t.as_str())).cloned().collect();
        for old in current.tables.keys().filter(|t| !wanted.tables.contains_key(*t) && !choices.table_renames.contains_key(*t)) {
            match &choices.explicit {
                Some(explicit) if !explicit.drop_tables.contains(old) => planner.gone_table(old),
                _ => {
                    planner.plan.drops.push((old.clone(), search_drop(&current.tables[old])));
                    planner.plan.loses.push(old.clone());
                    for column in &current.tables[old].columns {
                        planner.free_files(old, column);
                    }
                }
            }
        }
        for (new, wanted_table) in &wanted.tables {
            let old = if current.tables.contains_key(new) {
                new.as_str()
            } else if let Some(old) = targets.get(new.as_str()) {
                old
            } else {
                continue;
            };
            planner.table(old, new, &current.tables[old], wanted_table)?;
        }
        planner.plan.loses.sort();
        planner.plan.loses.dedup();
        planner.plan.reads_json.sort();
        planner.plan.reads_json.dedup();
        planner.plan.needed.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(planner.plan)
    }

    fn gone_table(&mut self, old: &str) {
        let path = self.names.path(old, None);
        let mut alternatives: Vec<Alternative> = self
            .plan
            .creates
            .iter()
            .map(|new| {
                let to = self.names.path(new, None);
                Alternative {
                    flags: vec![rename_flag(&path, &to)],
                    explanation: format!("the collection {path} is now called {to}, and its rows are kept"),
                }
            })
            .collect();
        alternatives.push(Alternative {
            flags: vec![format!("--allow-drop {path}")],
            explanation: format!("the collection {path} is removed with its rows"),
        });
        self.plan.needed.push(Needed { path, reason: "the schema no longer has this collection".into(), alternatives });
    }

    fn table(&mut self, old: &str, new: &str, current: &Table, wanted: &Table) -> Result<(), GenerateError> {
        let renamed: BTreeMap<&str, &str> = self
            .choices
            .column_renames
            .iter()
            .filter(|((table, _), _)| table == new)
            .map(|((_, column), old_column)| (column.as_str(), old_column.as_str()))
            .collect();
        let sources: Vec<(&Column, Option<&Column>)> = wanted
            .columns
            .iter()
            .map(|column| {
                let source =
                    renamed.get(column.name.as_str()).map_or_else(|| current.column(&column.name), |old_column| current.column(old_column));
                (column, source)
            })
            .collect();
        let kept: BTreeSet<&str> = sources.iter().filter_map(|(_, source)| source.map(|s| s.name.as_str())).collect();
        // `_doc` is never a rename target: SQLite assigns it.
        let fresh: Vec<&Column> =
            sources.iter().filter(|(column, source)| source.is_none() && column.name != DOC_COLUMN).map(|(column, _)| *column).collect();
        let mut rebuild = old != new || !renamed.is_empty();
        // The new columns that an undecided gone column may be renamed to: a backfill for one of them
        // is asked only after the decision, which may make it unused.
        let mut offered: BTreeSet<String> = BTreeSet::new();
        for gone in current.columns.iter().filter(|column| !kept.contains(column.name.as_str())) {
            rebuild = true;
            // A gone `_doc` (the collection no longer has search) needs no decision and loses no data:
            // it is a key that SQLite assigned, and only the search index refers to it.
            if gone.name == DOC_COLUMN {
                continue;
            }
            match &self.choices.explicit {
                Some(explicit) if !explicit.drop_columns.contains(&(old.to_string(), gone.name.clone())) => {
                    let kind = Kind::of(gone);
                    offered.extend(fresh.iter().filter(|column| Kind::of(column).same(&kind)).map(|column| column.name.clone()));
                    self.gone_column(old, new, gone, &fresh);
                }
                _ => {
                    self.plan.loses.push(format!("{old}.{}", gone.name));
                    self.free_files(old, gone);
                }
            }
        }
        let mut copies = Vec::new();
        for (column, source) in &sources {
            let key = (new.to_string(), column.name.clone());
            match source {
                None if offered.contains(&column.name) => {}
                // Each row gets its own document: an id from the SQL, and its document row from the step after the SQL.
                // The down of a drop adds the column again the same way.
                None if Kind::of(column) == Kind::Yjs => {
                    copies.push((column.name.clone(), NEW_DOCUMENT_ID.to_string()));
                    if let Some(field) = self.names.file_field(new, &column.name) {
                        self.plan.files.push(FileStep::Documents(field));
                    }
                }
                None if column.not_null && column.default.is_none() && !column.primary_key => {
                    if let Some(value) = self.value_for(&key, column, Why::NewRequired, &mut Vec::new(), &mut Vec::new()) {
                        copies.push((column.name.clone(), value));
                    }
                }
                None => {}
                Some(source) => {
                    copies.push((column.name.clone(), self.convert(&key, source, column)?));
                    let (from_kind, to_kind) = (Kind::of(source), Kind::of(column));
                    let moved = old != new || source.name != column.name;
                    let fields = || Some((self.names.file_field(old, &source.name)?, self.names.file_field(new, &column.name)?));
                    match (from_kind, to_kind) {
                        (Kind::File, Kind::File) => {
                            if let Some((from, to)) = fields().filter(|_| moved) {
                                self.plan.files.push(FileStep::Move { from, to });
                            }
                        }
                        // `convert` refused a type change to or from `yjs`: both are `yjs` here.
                        (Kind::Yjs, _) => {
                            if let Some((from, to)) = fields().filter(|_| moved) {
                                self.plan.files.push(FileStep::MoveDocuments { from, to });
                            }
                        }
                        (_, Kind::File) => {}
                        _ => self.free_files(old, source),
                    }
                }
            }
        }
        if !rebuild {
            let single = |table: &Table| Shape { tables: BTreeMap::from([(new.to_string(), table.clone())]), objects: Vec::new() };
            let differences = compare(&single(current), &single(wanted));
            if differences.is_empty() {
                return Ok(());
            }
            // With no rebuild, the search objects change only when they differ.
            let search = if current.search == wanted.search {
                SearchChange::default()
            } else {
                SearchChange { drop: search_drop(current), create: self.search_create(new, wanted)? }
            };
            if let Some(op) = self.in_place(new, &differences, current, wanted, search) {
                self.plan.ops.push(op);
                return Ok(());
            }
        }
        // A rebuild drops the old table with its triggers, so it always drops and makes the objects again.
        let search = SearchChange { drop: search_drop(current), create: self.search_create(new, wanted)? };
        self.plan.ops.push(TableOp::Rebuild { old: old.to_string(), new: new.to_string(), copies, search });
        Ok(())
    }

    /// A free of the files of `column` of the old table `table`, when it is a `file` column; a drop of its documents,
    /// when it is a `yjs` column (review I4).
    fn free_files(&mut self, table: &str, column: &Column) {
        let step: fn(FileField) -> FileStep = match Kind::of(column) {
            Kind::File => FileStep::Free,
            Kind::Yjs => FileStep::DropDocuments,
            _ => return,
        };
        if let Some(field) = self.names.file_field(table, &column.name) {
            self.plan.files.push(step(field));
        }
    }

    /// The statements that make the wanted search objects of `table`, with the fill; none when it has none.
    fn search_create(&self, table: &str, wanted: &Table) -> Result<Vec<String>, GenerateError> {
        if wanted.search.is_empty() {
            return Ok(Vec::new());
        }
        self.source.search_create(table, true).map_err(GenerateError::Ddl)
    }

    fn gone_column(&mut self, old: &str, new: &str, gone: &Column, fresh: &[&Column]) {
        let path = self.names.path(old, Some(&gone.name));
        let kind = Kind::of(gone);
        let mut alternatives: Vec<Alternative> = fresh
            .iter()
            .filter(|column| Kind::of(column).same(&kind))
            .map(|column| {
                let to = self.names.path(new, Some(&column.name));
                Alternative {
                    flags: vec![rename_flag(&path, &to)],
                    explanation: format!("the field {path} is now called {to}, and its values are kept"),
                }
            })
            .collect();
        alternatives.push(Alternative {
            flags: vec![format!("--allow-drop {path}")],
            explanation: format!("the field {path} is removed with its values"),
        });
        self.plan.needed.push(Needed { path, reason: "the schema no longer has this field".into(), alternatives });
    }

    /// The in-place steps for these differences, or `None` when one of them needs a rebuild. A difference
    /// of the search objects never needs one: `search` drops and makes them.
    fn in_place(&self, table: &str, differences: &[Difference], current: &Table, wanted: &Table, search: SearchChange) -> Option<TableOp> {
        let (mut drop_indexes, mut add_columns, mut create_indexes) = (Vec::new(), Vec::new(), Vec::new());
        for difference in differences {
            match difference {
                Difference::SearchMissing { .. } | Difference::SearchExtra { .. } | Difference::SearchChanged { .. } => {}
                Difference::ColumnMissing { column, .. } if self.source.addable(table, wanted.column(column)?) => {
                    add_columns.push(column.clone());
                }
                Difference::IndexExtra { index, .. } if !automatic(index) => drop_indexes.push(index.name.clone()),
                Difference::IndexMissing { index, .. } if !automatic(index) => create_indexes.push(index.clone()),
                _ => return None,
            }
        }
        let kept: BTreeSet<&str> =
            current.indexes.iter().map(|index| index.name.as_str()).filter(|name| !drop_indexes.iter().any(|d| d == name)).collect();
        if create_indexes.iter().any(|index| kept.contains(index.name.as_str())) {
            return None;
        }
        Some(TableOp::InPlace { table: table.to_string(), drop_indexes, add_columns, create_indexes, search })
    }

    /// The value for the rows of a column that need one: the backfill (up) or the old default (down).
    /// Records what is missing in `flags` and `reasons` (up) or as a `Needed` with no alternative (down).
    fn value_for(&mut self, key: &Key, column: &Column, why: Why, flags: &mut Vec<String>, reasons: &mut Vec<String>) -> Option<String> {
        let path = self.names.path(&key.0, Some(&key.1));
        match &self.choices.explicit {
            Some(explicit) => {
                if let Some(value) = explicit.backfill.get(key) {
                    self.plan.used.backfill.insert(key.clone());
                    return Some(value.clone());
                }
                flags.push(backfill_flag(&path, "<value>"));
                reasons.push(why.asked().to_string());
                // A new required column alone: the caller has no Needed of its own.
                if matches!(why, Why::NewRequired) {
                    self.plan.needed.push(Needed {
                        path: path.clone(),
                        reason: why.asked().into(),
                        alternatives: vec![Alternative {
                            flags: std::mem::take(flags),
                            explanation: format!("the up step writes the value into every existing row of {path}"),
                        }],
                    });
                }
                None
            }
            None => {
                if column.default.is_some() {
                    return self.default_value(key, column);
                }
                self.plan.needed.push(Needed {
                    path,
                    reason: why.derived(&self.names.path(&key.0, Some(&key.1))),
                    alternatives: Vec::new(),
                });
                None
            }
        }
    }

    /// The default of the column as a value for rows, when it is one literal. A default read from a
    /// hand-written table (the down's old shape) can be another expression: `DEFAULT "x"` is the
    /// string x in a `DEFAULT` clause and the column x inside an expression. Then the down needs a
    /// value that it does not have (a `Needed` with no alternative), and is omitted.
    fn default_value(&mut self, key: &Key, column: &Column) -> Option<String> {
        let default = column.default.as_ref()?;
        if one_literal(default) {
            return Some(default.clone());
        }
        let path = self.names.path(&key.0, Some(&key.1));
        self.plan.needed.push(Needed {
            reason: format!(
                "the down would write the old default {default} of {path} into rows, and that default is not one literal value"
            ),
            path,
            alternatives: Vec::new(),
        });
        None
    }

    /// The copy expression of a column that the old table has (see the module documentation).
    fn convert(&mut self, key: &Key, source: &Column, column: &Column) -> Result<String, GenerateError> {
        let path = self.names.path(&key.0, Some(&key.1));
        let (from, to) = (Kind::of(source), Kind::of(column));
        let mut expression = ident(&source.name);
        let (mut flags, mut reasons, mut explanations) = (Vec::new(), Vec::new(), Vec::new());
        let mut lost = false;
        if let Kind::Other(sql_type) = &to
            && !sql_type.is_empty()
            && !STRICT_TYPES.contains(&sql_type.as_str())
        {
            // A declared type of a hand-written table goes into CAST only when it is a type name.
            self.plan.needed.push(Needed {
                reason: format!(
                    "the down would convert {path} to the declared type {sql_type}, which is not a type name of a STRICT table"
                ),
                path,
                alternatives: Vec::new(),
            });
            return Ok(ident(&source.name));
        }
        // Ruling I3d (Task 6): a changed field gives no safe way to map the old values to document ids, or the ids to other
        // values. The author drops the field and adds it again.
        if from != to && (from == Kind::Yjs || to == Kind::Yjs) {
            return Err(GenerateError::YjsTypeChange { path, from: from.name().to_string(), to: to.name().to_string() });
        }
        if !from.same(&to) {
            // The down (no explicit decisions) uses the inverse of the up's conversion where one exists.
            let derived = self.choices.explicit.is_none();
            let inverted = derived.then(|| inverse(&from, &to, &expression)).flatten();
            let (converted, lossy) = match inverted {
                Some((inverse, reads_json)) => {
                    if reads_json {
                        self.plan.reads_json.push(format!("{}.{}", key.0, key.1));
                    }
                    (inverse, reads_json)
                }
                None => conversion(&from, &to, &expression),
            };
            expression = converted;
            lost = lossy;
            reasons.push(format!("the type changes from {} to {}", from.name(), to.name()));
            explanations.push(format!("the up step converts each value of {path}{}", if lossy { ", and can lose values" } else { "" }));
            if let Some(explicit) = &self.choices.explicit {
                if explicit.allow_cast.contains(key) {
                    self.plan.used.cast.insert(key.clone());
                } else {
                    flags.push(format!("--allow-cast {path}"));
                }
                if lossy {
                    if explicit.allow_lossy.contains(key) {
                        self.plan.used.lossy.insert(key.clone());
                    } else {
                        flags.push(format!("--allow-lossy {path}"));
                        reasons.push("the conversion can lose values".into());
                    }
                }
            }
        }
        let mut nulls_filled = false;
        // A null of a field that becomes NOT NULL gets the default when the field has one, else the backfill.
        let fills_nulls = column.not_null && column.default.is_none();
        if let Kind::Enum(values) = &to {
            let fits = matches!(&from, Kind::Enum(old) if old.iter().all(|value| values.contains(value)));
            if !fits {
                let why = if matches!(from, Kind::Enum(_)) { Why::EnumLoses } else { Why::BecomesEnum };
                if let Some(value) = self.value_for(key, column, why, &mut flags, &mut reasons) {
                    let list = values
                        .iter()
                        .map(|value| literal(&Value::Text(value.clone())))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|source| GenerateError::Literal { flag: path.to_string(), source })?
                        .join(", ");
                    // The CASE fills the nulls too, unless null stays null or the default fills it below
                    // (a NOT NULL source has no null).
                    let keep = if fills_nulls || (column.not_null && source.not_null) {
                        format!("{expression} IN ({list})")
                    } else {
                        format!("{expression} IS NULL OR {expression} IN ({list})")
                    };
                    expression = format!("CASE WHEN {keep} THEN {expression} ELSE {value} END");
                    lost = true;
                    nulls_filled = fills_nulls;
                } else {
                    explanations.push(format!("the up step writes the value into the rows of {path} that hold another value"));
                    // The one backfill that it asks for also fills the nulls, through the CASE.
                    nulls_filled = fills_nulls;
                }
            }
        }
        if column.not_null && !source.not_null && !nulls_filled {
            let value = match &column.default {
                Some(_) => self.default_value(key, column),
                None => {
                    let value = self.value_for(key, column, Why::BecomesRequired, &mut flags, &mut reasons);
                    if value.is_none() {
                        explanations.push(format!("the up step writes the value into the rows of {path} that hold null"));
                    }
                    value
                }
            };
            if let Some(value) = value {
                expression = format!("COALESCE({expression}, {value})");
                // The nulls become the value: a round trip cannot give them back.
                lost = true;
            }
        }
        if !flags.is_empty() {
            self.plan.needed.push(Needed {
                path,
                reason: reasons.join("; "),
                alternatives: vec![Alternative { flags, explanation: explanations.join("; ") }],
            });
        }
        if lost {
            self.plan.loses.push(format!("{}.{}", key.0, key.1));
        }
        Ok(expression)
    }
}

/// The statements of a plan, in the order of the module documentation.
fn emit(plan: &Plan, source: &Source<'_>) -> Result<Vec<String>, DdlError> {
    let mut out = Vec::new();
    for table in &plan.creates {
        out.push(source.create(table, table)?);
        out.extend(source.indexes(table)?);
        // A new table has no rows: its index needs no fill.
        out.extend(source.search_create(table, false)?);
    }
    for op in &plan.ops {
        let search = match op {
            TableOp::InPlace { search, .. } | TableOp::Rebuild { search, .. } => search,
        };
        out.extend(search.drop.iter().cloned());
        match op {
            TableOp::InPlace { table, drop_indexes, add_columns, create_indexes, .. } => {
                out.extend(drop_indexes.iter().map(|name| format!("DROP INDEX {};", ident(name))));
                for column in add_columns {
                    out.push(format!("ALTER TABLE {} ADD COLUMN {};", ident(table), source.column(table, column)?));
                }
                for index in create_indexes {
                    out.push(source.index(table, index)?);
                }
            }
            TableOp::Rebuild { old, new, copies, .. } => {
                let temporary = format!("{TEMPORARY}{new}");
                out.push(source.create(new, &temporary)?);
                if !copies.is_empty() {
                    let columns: Vec<String> = copies.iter().map(|(column, _)| ident(column)).collect();
                    let expressions: Vec<&str> = copies.iter().map(|(_, expression)| expression.as_str()).collect();
                    out.push(format!(
                        "INSERT INTO {} ({})\nSELECT {} FROM {};",
                        ident(&temporary),
                        columns.join(", "),
                        expressions.join(", "),
                        ident(old)
                    ));
                }
                out.push(format!("DROP TABLE {};", ident(old)));
                out.push(format!("ALTER TABLE {} RENAME TO {};", ident(&temporary), ident(new)));
                out.extend(source.indexes(new)?);
            }
        }
        out.extend(search.create.iter().cloned());
    }
    for (table, search_drop) in &plan.drops {
        out.extend(search_drop.iter().cloned());
        out.push(format!("DROP TABLE {};", ident(table)));
    }
    Ok(out)
}
