//! The file steps of a migration (part 1e-2): what a migration does with the files that a `file` field holds when it
//! renames the field or its collection, or drops it.
//!
//! The references of files (`_file_refs`) name a field by its collection address and its field name, so a rename that
//! only the SQL carries would leave them at a name that no schema has. A step is a line of the migration file, in the
//! section that it belongs to, before the statements:
//!
//! ```sql
//! -- This step moves the files of: notes/notes.cover to notes/memos.image
//! -- This step frees the files of: notes/notes.photo
//! ```
//!
//! - The generator writes a move for each `file` column that a rename keeps (a field rename, a collection rename, or
//!   both), and a free for each `file` column that a migration drops, with its table or alone, or casts to another type.
//!   The down section gets the steps of the down.
//! - The runner runs the steps of a file after its SQL, in the same transaction, with bound values
//!   ([`ferrobase_data::files::move_field_refs`], [`ferrobase_data::files::free_field_refs`]). A database with no table
//!   of references (a scratch database) has no file, and the steps do nothing there.
//! - A hand-written migration may carry the same lines. A rename with no move line leaves the references at the old
//!   name: the start sweep keeps them and logs them, and never frees a file for that alone.
use std::fmt;

use ferrobase_data::{CollectionName, PackageName};

use crate::{generate::is_file_column, shape::Shape};

pub(crate) const MOVES: &str = "-- This step moves the files of: ";
pub(crate) const FREES: &str = "-- This step frees the files of: ";
pub(crate) const DOCUMENTS: &str = "-- This step makes the documents of: ";

/// A `file` field by its collection address and its name: `notes/notes.cover`.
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
    /// The field (or its collection) is renamed: its references move to the new name.
    Move {
        /// The old field.
        from: FileField,
        /// The new field.
        to: FileField,
    },
    /// The field is gone, or is no longer a `file` field: its files are freed.
    Free(FileField),
    /// A new `yjs` field: the SQL gave each row its own document id, and this step makes the `_yjs_documents` row of each
    /// (plan 2d-3 Task 6).
    Documents(FileField),
}

impl FileStep {
    /// The line of the migration file, with no newline.
    #[must_use]
    pub fn line(&self) -> String {
        match self {
            FileStep::Move { from, to } => format!("{MOVES}{from} to {to}"),
            FileStep::Free(field) => format!("{FREES}{field}"),
            FileStep::Documents(field) => format!("{DOCUMENTS}{field}"),
        }
    }

    /// Reads a line that starts with one of the prefixes; `None` when the rest has the wrong form.
    pub(crate) fn parse_line(line: &str) -> Option<FileStep> {
        if let Some(rest) = line.strip_prefix(MOVES) {
            let (from, to) = rest.split_once(" to ")?;
            return Some(FileStep::Move { from: FileField::parse(from)?, to: FileField::parse(to)? });
        }
        if let Some(rest) = line.strip_prefix(DOCUMENTS) {
            return FileField::parse(rest).map(FileStep::Documents);
        }
        line.strip_prefix(FREES).and_then(FileField::parse).map(FileStep::Free)
    }

    /// True when the line is meant as a step: it starts with one of the prefixes.
    pub(crate) fn is_step_line(line: &str) -> bool {
        line.starts_with(MOVES) || line.starts_with(FREES) || line.starts_with(DOCUMENTS)
    }

    /// True when the line is nearly a step line but is not one: indented, another case, other spaces after `--` or
    /// between the words. As a plain comment it would carry no step, so `parse` refuses it.
    pub(crate) fn is_near_step_line(line: &str) -> bool {
        if FileStep::is_step_line(line) {
            return false;
        }
        let Some(rest) = line.trim().strip_prefix("--") else { return false };
        let words = rest.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        words.starts_with("this step moves the files of")
            || words.starts_with("this step frees the files of")
            || words.starts_with("this step makes the documents of")
    }

    /// Checks the step against the package of its migration file and against `shape`, the tables after the SQL of its
    /// section; `Err` says why it does not fit. Each collection is of `package`. A free names a field that is no `file`
    /// column now (dropped, or cast away). A move goes from a field that is no `file` column now to one that is.
    pub(crate) fn check(&self, package: &PackageName, shape: &Shape) -> Result<(), String> {
        let is_file = |field: &FileField| {
            shape.tables.get(&field.collection.table()).and_then(|table| table.column(&field.field)).is_some_and(is_file_column)
        };
        let fields = match self {
            FileStep::Move { from, to } => vec![from, to],
            FileStep::Free(field) | FileStep::Documents(field) => vec![field],
        };
        for field in &fields {
            let of_package = field.collection.package().map_or(package.is_builtin(), |owner| owner == package);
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
            // The column of a `yjs` field has the shape of a `file` column (a 26-character id).
            FileStep::Documents(field) if !is_file(field) => {
                Err(format!("makes the documents of {field}, which is not a yjs field after the SQL of the section"))
            }
            _ => Ok(()),
        }
    }

    /// Runs the step on `conn`, inside the transaction of the migration.
    pub(crate) fn run(&self, conn: &rusqlite::Connection, now_ms: i64) -> rusqlite::Result<usize> {
        match self {
            FileStep::Move { from, to } => {
                ferrobase_data::files::move_field_refs(conn, &from.collection, &from.field, &to.collection, &to.field)
            }
            FileStep::Free(field) => ferrobase_data::files::free_field_refs(conn, &field.collection, &field.field, now_ms),
            FileStep::Documents(field) => ferrobase_data::yjs::make_documents(conn, &field.collection, &field.field, now_ms),
        }
    }
}
