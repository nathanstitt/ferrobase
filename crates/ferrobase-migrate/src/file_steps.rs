//! The file steps of a migration (part 1e-2): what a migration does with the files that a `file` field holds, and with
//! the documents that a `yjs` field holds (plan 2d-3 Task 6), when it renames the field or its collection, drops it, or
//! (for `yjs`) adds it.
//!
//! The references of files (`_file_refs`) and the document rows (`_yjs_documents`) name a field by its collection
//! address and its field name, so a rename that only the SQL carries would leave them at a name that no schema has. A
//! step is a line of the migration file, in the section that it belongs to, before the statements:
//!
//! ```sql
//! -- This step moves the files of: notes/notes.cover to notes/memos.image
//! -- This step frees the files of: notes/notes.photo
//! -- This step makes the documents of: notes/notes.body
//! -- This step moves the documents of: notes/notes.body to notes/notes.text
//! -- This step drops the documents of: notes/notes.body
//! ```
//!
//! - The generator writes a move for each `file` or `yjs` column that a rename keeps (a field rename, a collection
//!   rename, or both), a free for each `file` column that a migration drops, with its table or alone, or casts to
//!   another type, a drop of the documents for each `yjs` column that it drops, and a make of the documents for each
//!   `yjs` column that it adds to a table with rows. A type change to or from `yjs` is refused (Task 6, ruling I3d). The
//!   down section gets the steps of the down.
//! - The runner runs the steps of a file after its SQL, in the same transaction, with bound values
//!   ([`ferrobase_data::files::move_field_refs`], [`ferrobase_data::files::free_field_refs`],
//!   [`ferrobase_data::yjs::make_documents`], [`ferrobase_data::yjs::move_documents`],
//!   [`ferrobase_data::yjs::drop_documents`]). A database with no table of references or of documents (a scratch
//!   database) has no file and no document, and the steps do nothing there.
//! - A hand-written migration may carry the same lines. A rename with no move line leaves the references at the old
//!   name: the start sweep keeps them and logs them, and never frees a file for that alone.
use std::fmt;

use ferrobase_data::{CollectionName, PackageName};

use crate::{
    generate::{is_file_column, is_yjs_column},
    shape::Shape,
    sql::ident,
};

pub(crate) const MOVES: &str = "-- This step moves the files of: ";
pub(crate) const FREES: &str = "-- This step frees the files of: ";
pub(crate) const DOCUMENTS: &str = "-- This step makes the documents of: ";
pub(crate) const MOVES_DOCUMENTS: &str = "-- This step moves the documents of: ";
pub(crate) const DROPS_DOCUMENTS: &str = "-- This step drops the documents of: ";

/// A `file` or `yjs` field by its collection address and its name: `notes/notes.cover`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileField {
    /// The collection.
    pub collection: CollectionName,
    /// The field.
    pub field: String,
}

impl fmt::Display for FileField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.collection, self.field)
    }
}

impl FileField {
    /// Reads `<address>.<field>`; a field is `[a-z][a-z0-9_]*`.
    fn parse(text: &str) -> Option<FileField> {
        let (address, field) = text.split_once('.')?;
        let field_ok = field.starts_with(|c: char| c.is_ascii_lowercase())
            && field.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        let collection = CollectionName::parse(address).ok()?;
        field_ok.then(|| FileField { collection, field: field.to_string() })
    }
}

/// One file step of a migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileStep {
    /// The `file` field (or its collection) is renamed: its references move to the new name.
    Move {
        /// The old field.
        from: FileField,
        /// The new field.
        to: FileField,
    },
    /// The `file` field is gone, or is no longer a `file` field: its files are freed.
    Free(FileField),
    /// A new `yjs` field: the SQL gave each row its own document id, and this step makes the `_yjs_documents` row of each
    /// (plan 2d-3 Task 6).
    Documents(FileField),
    /// The `yjs` field (or its collection) is renamed: its documents move to the new name (review I4).
    MoveDocuments {
        /// The old field.
        from: FileField,
        /// The new field.
        to: FileField,
    },
    /// The `yjs` field is gone: its documents are deleted with their content (review I4).
    DropDocuments(FileField),
}

/// Why a step did not run.
#[derive(Debug)]
pub(crate) enum StepError {
    /// The step does not fit the data: `Display` says why.
    Refused(String),
    /// SQLite failed.
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for StepError {
    fn from(error: rusqlite::Error) -> StepError {
        StepError::Sql(error)
    }
}

impl FileStep {
    /// The line of the migration file, with no newline.
    #[must_use]
    pub fn line(&self) -> String {
        match self {
            FileStep::Move { from, to } => format!("{MOVES}{from} to {to}"),
            FileStep::Free(field) => format!("{FREES}{field}"),
            FileStep::Documents(field) => format!("{DOCUMENTS}{field}"),
            FileStep::MoveDocuments { from, to } => format!("{MOVES_DOCUMENTS}{from} to {to}"),
            FileStep::DropDocuments(field) => format!("{DROPS_DOCUMENTS}{field}"),
        }
    }

    /// Reads a line that starts with one of the prefixes; `None` when the rest has the wrong form.
    pub(crate) fn parse_line(line: &str) -> Option<FileStep> {
        let pair = |rest: &str| -> Option<(FileField, FileField)> {
            let (from, to) = rest.split_once(" to ")?;
            Some((FileField::parse(from)?, FileField::parse(to)?))
        };
        if let Some(rest) = line.strip_prefix(MOVES) {
            return pair(rest).map(|(from, to)| FileStep::Move { from, to });
        }
        if let Some(rest) = line.strip_prefix(MOVES_DOCUMENTS) {
            return pair(rest).map(|(from, to)| FileStep::MoveDocuments { from, to });
        }
        if let Some(rest) = line.strip_prefix(DOCUMENTS) {
            return FileField::parse(rest).map(FileStep::Documents);
        }
        if let Some(rest) = line.strip_prefix(DROPS_DOCUMENTS) {
            return FileField::parse(rest).map(FileStep::DropDocuments);
        }
        line.strip_prefix(FREES).and_then(FileField::parse).map(FileStep::Free)
    }

    /// True when the line is meant as a step: it starts with one of the prefixes.
    pub(crate) fn is_step_line(line: &str) -> bool {
        [MOVES, FREES, DOCUMENTS, MOVES_DOCUMENTS, DROPS_DOCUMENTS].iter().any(|prefix| line.starts_with(prefix))
    }

    /// True when the line is nearly a step line but is not one: indented, another case, other spaces after `--` or
    /// between the words. As a plain comment it would carry no step, so `parse` refuses it.
    pub(crate) fn is_near_step_line(line: &str) -> bool {
        if FileStep::is_step_line(line) {
            return false;
        }
        let Some(rest) = line.trim().strip_prefix("--") else { return false };
        let words = rest.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        [
            "this step moves the files of",
            "this step frees the files of",
            "this step makes the documents of",
            "this step moves the documents of",
            "this step drops the documents of",
        ]
        .iter()
        .any(|start| words.starts_with(start))
    }

    /// Checks the step against the package of its migration file and against `shape`, the tables after the SQL of its
    /// section; `Err` says why it does not fit. Each collection is of `package`; for the app it is the built-in
    /// collection `users`, whose extra fields the app owns. A free names a field that is no `file` column now (dropped,
    /// or cast away). A move goes from a field that is no `file` column now to one that is. A make of the documents
    /// names a `yjs` column now (its check is the check of a document id, which no other field type has); a move of the
    /// documents goes from a field that is no `yjs` column now to one that is; a drop of the documents names a field that
    /// is no `yjs` column now.
    pub(crate) fn check(&self, package: &PackageName, shape: &Shape) -> Result<(), String> {
        let column = |field: &FileField| shape.tables.get(&field.collection.table()).and_then(|table| table.column(&field.field));
        let is_file = |field: &FileField| column(field).is_some_and(is_file_column);
        let is_yjs = |field: &FileField| column(field).is_some_and(is_yjs_column);
        let fields = match self {
            FileStep::Move { from, to } | FileStep::MoveDocuments { from, to } => vec![from, to],
            FileStep::Free(field) | FileStep::Documents(field) | FileStep::DropDocuments(field) => vec![field],
        };
        for field in &fields {
            let builtin_of_package = package.is_builtin() || (package.is_app() && field.collection.short() == "users");
            let of_package = field.collection.package().map_or(builtin_of_package, |owner| owner == package);
            if !of_package {
                return Err(format!("names {}, a collection of another package than {package}", field.collection));
            }
        }
        match self {
            FileStep::Free(field) if is_file(field) => {
                Err(format!("frees {field}, which is still a file field after the SQL of the section"))
            }
            FileStep::Move { from, .. } if is_file(from) => {
                Err(format!("moves from {from}, which is still a file field after the SQL of the section"))
            }
            FileStep::Move { to, .. } if !is_file(to) => {
                Err(format!("moves to {to}, which is not a file field after the SQL of the section"))
            }
            FileStep::Documents(field) if !is_yjs(field) => {
                Err(format!("makes the documents of {field}, which is not a yjs field after the SQL of the section"))
            }
            FileStep::MoveDocuments { from, .. } if is_yjs(from) => {
                Err(format!("moves the documents from {from}, which is still a yjs field after the SQL of the section"))
            }
            FileStep::MoveDocuments { to, .. } if !is_yjs(to) => {
                Err(format!("moves the documents to {to}, which is not a yjs field after the SQL of the section"))
            }
            FileStep::DropDocuments(field) if is_yjs(field) => {
                Err(format!("drops the documents of {field}, which is still a yjs field after the SQL of the section"))
            }
            _ => Ok(()),
        }
    }

    /// Runs the step on `conn`, inside the transaction of the migration, after [`FileStep::check`] passed for `shape`.
    pub(crate) fn run(&self, conn: &rusqlite::Connection, shape: &Shape, now_ms: i64) -> Result<usize, StepError> {
        match self {
            FileStep::Move { from, to } => {
                Ok(ferrobase_data::files::move_field_refs(conn, &from.collection, &from.field, &to.collection, &to.field)?)
            }
            FileStep::Free(field) => Ok(ferrobase_data::files::free_field_refs(conn, &field.collection, &field.field, now_ms)?),
            FileStep::Documents(field) => {
                let rows = document_ids(conn, shape, field)?;
                ferrobase_data::yjs::make_documents(conn, &field.collection, &field.field, &rows, now_ms).map_err(|error| match error {
                    ferrobase_data::yjs::DocumentsError::Storage(error) => StepError::Sql(error),
                    taken => StepError::Refused(taken.to_string()),
                })
            }
            FileStep::MoveDocuments { from, to } => {
                Ok(ferrobase_data::yjs::move_documents(conn, (&from.collection, &from.field), (&to.collection, &to.field))?)
            }
            FileStep::DropDocuments(field) => Ok(ferrobase_data::yjs::drop_documents(conn, &field.collection, &field.field)?),
        }
    }
}

/// The pairs `(record, document)` of the rows of a `yjs` field after the SQL of the section. The table and the column
/// are names of `shape` (read from the database after the SQL), and the column is a `yjs` column of it, checked here
/// again: only such names go into the text, each quoted by [`ident`]. Every value is read, none is written into text.
fn document_ids(conn: &rusqlite::Connection, shape: &Shape, field: &FileField) -> Result<Vec<(String, String)>, StepError> {
    let table_name = field.collection.table();
    let Some((table, column)) = shape
        .tables
        .get_key_value(&table_name)
        .and_then(|(table, columns)| columns.column(&field.field).filter(|column| is_yjs_column(column)).map(|column| (table, column)))
    else {
        return Err(StepError::Refused(format!("{field} is not a yjs field after the SQL of the section")));
    };
    // Allowed text built from a variable (Task 6, M1): identifiers only, each a checked name of the shape, quoted.
    let sql =
        format!("SELECT \"id\", {column} FROM {table} WHERE {column} IS NOT NULL", column = ident(&column.name), table = ident(table));
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
