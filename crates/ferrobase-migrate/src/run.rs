//! The migration runner (spec section 7): [`up`], [`down`], [`status`], and the start-up check
//! [`check_shape`].
//!
//! - A migration file is `NNNN_<name>.sql`: four digits from `0001` with no gap and no duplicate, and a
//!   name of `[a-z0-9_]+`. [`PackageMigrations::from_dir`] ignores a file that does not end in `.sql`
//!   and refuses a `.sql` file with another name, so that a typo is never skipped.
//! - The `_migrations` ledger holds, for each applied file, its package, its file name, the lower-case
//!   hex SHA-256 of its bytes and the time in milliseconds since the epoch, the exact text of its
//!   `-- down` section and the stored module of the `down` of its data step. The runner creates it in
//!   the transaction of the first `up`. [`ledger`] reads it; a ledger with no `down` column is
//!   [`RunError::LedgerOldFormat`]. A ledger with rows and none of the built-in package `ferrobase` was made by an older
//!   Ferrobase, which named its built-in package `core`: each entry that runs with the built-in set (`up`, `down_in`,
//!   [`run_operation`], [`status`]) refuses it with [`RunError::LedgerOldBuiltinName`] before it writes, and
//!   [`refuse_old_builtin_ledger`] gives the same check to a caller that reads the ledger first.
//! - Before anything runs, every package is checked: a bad name, a gap or a duplicate number, an
//!   applied file that changed or is gone, a pending file that sorts before an applied one, and a file
//!   that [`crate::parse`] refuses. Each error names the package and the file.
//! - All pending files of one `up` run in one transaction: core first, then the packages in the order that the caller
//!   gives (the binary gives the dependency order), the files in number order. A failure rolls everything back.
//! - A package cannot change a core table. The core tables are the tables that core's files make
//!   (run alone in a scratch in-memory database). After each package file, their shape (columns,
//!   constraints, indexes, and the triggers on them) must be what it was before the first package file
//!   of the `up`; else the whole `up` fails and names the file and the table. This needs core's files in
//!   the call, as `serve` and the commands always give them.
//! - A package changes only its own tables. The owner of a table comes from its name
//!   ([`ferrobase_data::table_owner`], over every package that the `up` is given). After each package file, the tables
//!   of the other packages of the run, with their indexes and triggers, must be what they were before it
//!   ([`RunError::ForeignTableChanged`]).
//! - [`run_statements`] is the one place that runs migration SQL. It turns foreign keys off before
//!   `BEGIN IMMEDIATE` (with foreign keys on, the `DROP TABLE` of a table rebuild deletes or nulls the
//!   rows of the tables that reference it, and the commit succeeds), runs
//!   `PRAGMA foreign_key_check` before the commit, and turns foreign keys on again on every path out.
//! - The file steps of a section ([`crate::FileStep`]) run right after its statements, in the same transaction, with
//!   bound values: a rename of a `file` field moves its references, a drop frees its files; a new `yjs` field makes its
//!   documents, a rename moves them, a drop deletes them. Each step is checked first ([`RunError::FileStep`]): its
//!   collections are of the package of the file, a free names no `file` column of the tables after the SQL, a move goes
//!   from no `file` column to a `file` column, and the steps of documents check `yjs` columns the same way. A make of
//!   the documents that finds a document id of another document fails too.
//! - A package file that drops or renames the table of one of its collections deletes the audit rows of that collection
//!   in the same transaction, and the transaction raises (plan Task 8b, ruling 15): a later version that adds a
//!   collection with the same name must not show the old rows under its new read rule.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    time::Instant,
};

use ferrobase_data::{CollectionName, PackageName, Schema};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::{
    app_users::check_app_section,
    compare::{Difference, compare},
    ddl::wanted_shape,
    file::{FileError, down_loss_entries, down_section, parse, parse_down},
    file_steps::{FileStep, StepError},
    lex,
    read::{ShapeError, read_shape},
    shape::{ObjectKind, USERS_TABLE},
};

const LEDGER: &str = "CREATE TABLE IF NOT EXISTS _migrations (package TEXT NOT NULL, name TEXT NOT NULL, checksum TEXT NOT NULL, applied_at INTEGER NOT NULL, down TEXT, down_step TEXT, data_step INTEGER NOT NULL CHECK (data_step IN (0, 1)), PRIMARY KEY (package, name)) STRICT";

/// The most foreign-key violations that an error lists.
const MAX_VIOLATIONS: usize = 10;

/// The end of the name of a data step file: `NNNN_<name>.data.ts` belongs to `NNNN_<name>.sql`.
const DATA_STEP_SUFFIX: &str = ".data.ts";

/// One migration file: its file name and its exact bytes, and the bytes of its data step when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationFile {
    /// The file name, such as `0001_init.sql`.
    pub name: String,
    /// The bytes of the file. The checksum is taken of these, and of the data step.
    pub bytes: Vec<u8>,
    /// The bytes of the TypeScript data step beside the file (`0001_init.data.ts`), which a pool runs right after the
    /// SQL; the checksum covers them (see [`file_checksum`]).
    pub data: Option<Vec<u8>>,
}

impl MigrationFile {
    /// A file with this name and these bytes, and no data step.
    pub fn new(name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> MigrationFile {
        MigrationFile { name: name.into(), bytes: bytes.into(), data: None }
    }

    /// The same file with the data step `data`.
    #[must_use]
    pub fn with_data(self, data: impl Into<Vec<u8>>) -> MigrationFile {
        MigrationFile { data: Some(data.into()), ..self }
    }

    /// The name of the file of the data step: `0002_titles.sql` has `0002_titles.data.ts`.
    #[must_use]
    pub fn data_name(&self) -> String {
        format!("{}{DATA_STEP_SUFFIX}", self.stem())
    }

    /// The name without `.sql`: the migration as a data step names it.
    #[must_use]
    pub fn stem(&self) -> &str {
        self.name.strip_suffix(".sql").unwrap_or(&self.name)
    }
}

/// The checksum that the ledger records for a file: the SHA-256 of its bytes; for a file with a data step, the SHA-256 of
/// the SQL bytes, one 0 byte and the bytes of the data step. A change of either file is a change of the migration.
#[must_use]
pub fn file_checksum(file: &MigrationFile) -> String {
    match &file.data {
        None => checksum(&file.bytes),
        Some(data) => {
            let mut both = Vec::with_capacity(file.bytes.len() + 1 + data.len());
            both.extend_from_slice(&file.bytes);
            both.push(0);
            both.extend_from_slice(data);
            checksum(&both)
        }
    }
}

/// Which way a data step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// `up`, right after the SQL of the migration.
    Up,
    /// `down`, right before the SQL down section of the migration.
    Down,
}

impl Direction {
    /// The name of the function of the step.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Up => "up",
            Direction::Down => "down",
        }
    }
}

/// The runner of the data steps (ruling 2 of part 3b): it runs the `up` (or `down`) of the data step of
/// `package`/`migration` on `conn`, inside the open migration transaction. `Err` is the message of the failure; the
/// runner then rolls the whole start back.
pub trait DataStep {
    /// Runs the step. `migration` is the file name of the migration without `.sql`.
    ///
    /// # Errors
    ///
    /// The message of the failure of the step.
    fn run(&mut self, conn: &Connection, package: &PackageName, migration: &str, direction: Direction) -> Result<(), String>;

    /// True when the step of `package`/`migration` has a `down`. [`down_with`] asks before it runs anything, so that a
    /// step with no `down` stops the reversal at its migration with nothing changed. A runner that cannot tell answers
    /// true (the default), and its `run` then fails.
    fn has_down(&self, _package: &PackageName, _migration: &str) -> bool {
        true
    }

    /// The module that the ledger stores for the `down` of the step of `package`/`migration`: the standalone code that
    /// [`DataStep::run_stored`] runs when the files of the migration are gone. `None` when the step has no `down`, or
    /// when the runner has no such module.
    fn down_code(&self, _package: &PackageName, _migration: &str) -> Option<String> {
        None
    }

    /// Runs the stored `down` module `code` of `package`/`migration` on `conn`, inside the open migration transaction.
    ///
    /// # Errors
    ///
    /// The message of the failure of the step. The default runner has no stored step: `stored_step_unavailable`.
    fn run_stored(&mut self, _conn: &Connection, _package: &PackageName, _migration: &str, _code: &str) -> Result<(), String> {
        Err("stored_step_unavailable".into())
    }
}

/// A runner that runs no step: for the paths that read only the tables that the SQL of the migrations makes (the shape
/// that `migrate generate` and `migrate check` compare), where a data step cannot change a table.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkipDataSteps;

impl DataStep for SkipDataSteps {
    fn run(&mut self, _conn: &Connection, _package: &PackageName, _migration: &str, _direction: Direction) -> Result<(), String> {
        Ok(())
    }

    /// False: the runner never runs a step, so it has no `down` module to store (a scratch ledger needs none).
    fn has_down(&self, _package: &PackageName, _migration: &str) -> bool {
        false
    }
}

/// The migration files of one package, from its `migrations` directory or embedded in the binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMigrations {
    /// The package; [`PackageName::builtin`] for the core migrations.
    pub package: PackageName,
    /// The files, in any order.
    pub files: Vec<MigrationFile>,
    /// The private tables that the package declares, lower case: `Some` for a Rust package (also an empty set), `None`
    /// for core and for a JS package, which declare none. A `_` name that a `Some` set lacks and that starts with
    /// `_<package>_` is [`RunError::PrivateTableUndeclared`]; for `None` it stays [`RunError::ObjectNotOwned`].
    pub private_tables: Option<BTreeSet<String>>,
}

impl PackageMigrations {
    /// Reads the `.sql` files of `dir`, and the data step `NNNN_<name>.data.ts` beside each one that has it. A file that
    /// ends in neither is ignored; a missing directory gives no files.
    ///
    /// # Errors
    ///
    /// [`RunError::BadName`] for a `.sql` file whose name is not `NNNN_<name>.sql`, and for a `.data.ts` file that has no
    /// `.sql` file of the same name; and an I/O error.
    pub fn from_dir(package: PackageName, dir: &Path) -> Result<PackageMigrations, RunError> {
        if !dir.exists() {
            // A link that leads nowhere is no missing directory: it is refused as a link that leaves the package.
            if dir.symlink_metadata().is_ok() {
                let parent = dir.parent().unwrap_or(dir);
                let package_dir = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf());
                return Err(RunError::LinkOutside { path: dir.to_path_buf(), package_dir, dangling: true });
            }
            return Ok(PackageMigrations { package, files: Vec::new(), private_tables: None });
        }
        let read_dir = |source| RunError::ReadDir { dir: dir.to_path_buf(), source };
        // The migrations directory and each file in it resolve to a path inside the canonical directory of the package
        // (the parent of `migrations`), as the files of a manifest do.
        let package_dir = dir.parent().unwrap_or(dir).canonicalize().map_err(read_dir)?;
        let inside = |path: &Path| -> Result<(), RunError> {
            let canonical = path.canonicalize().map_err(|source| RunError::ReadFile { path: path.to_path_buf(), source })?;
            if canonical.starts_with(&package_dir) {
                Ok(())
            } else {
                Err(RunError::LinkOutside { path: path.to_path_buf(), package_dir: package_dir.clone(), dangling: false })
            }
        };
        inside(dir)?;
        let mut files = Vec::new();
        // The data steps by the name of their SQL file: (the name of the step file, its bytes).
        let mut steps: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
        for entry in std::fs::read_dir(dir).map_err(read_dir)? {
            let path = entry.map_err(read_dir)?.path();
            let name = path.file_name().map_or_default(|name| name.to_string_lossy().into_owned());
            let is_migration_file = name.ends_with(DATA_STEP_SUFFIX) || name.ends_with(".sql");
            // A link to nothing is no file, but it is no file to skip either: the files that run would differ from the
            // files that the directory lists.
            if is_migration_file && !path.exists() && path.symlink_metadata().is_ok() {
                return Err(RunError::LinkOutside { path, package_dir: package_dir.clone(), dangling: true });
            }
            if !path.is_file() {
                continue;
            }
            if is_migration_file {
                inside(&path)?;
            }
            if let Some(stem) = name.strip_suffix(DATA_STEP_SUFFIX) {
                let sql_name = format!("{stem}.sql");
                if number_of(&sql_name).is_none() {
                    return Err(RunError::BadName { package, file: name });
                }
                let bytes = std::fs::read(&path).map_err(|source| RunError::ReadFile { path: path.clone(), source })?;
                steps.insert(sql_name, (name, bytes));
                continue;
            }
            if !name.ends_with(".sql") {
                continue;
            }
            if number_of(&name).is_none() {
                return Err(RunError::BadName { package, file: name });
            }
            let bytes = std::fs::read(&path).map_err(|source| RunError::ReadFile { path: path.clone(), source })?;
            files.push(MigrationFile { name, bytes, data: None });
        }
        for (sql_name, (step_name, bytes)) in steps {
            match files.iter_mut().find(|file| file.name == sql_name) {
                Some(file) => file.data = Some(bytes),
                None => return Err(RunError::BadName { package, file: step_name }),
            }
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(PackageMigrations { package, files, private_tables: None })
    }
}

/// A migration that `up` applied or `down` reversed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// The package.
    pub package: PackageName,
    /// The file name.
    pub name: String,
    /// True when the migration has a data step (its writes are not stamped: the clients take new snapshots).
    pub data_step: bool,
}

/// An applied migration as [`status`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedStatus {
    /// The file name.
    pub name: String,
    /// When it was applied, in milliseconds since the epoch.
    pub applied_at: i64,
    /// True when the file is there and has the checksum that was recorded.
    pub checksum_ok: bool,
}

/// The applied and the pending migrations of one package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageStatus {
    /// The package.
    pub package: PackageName,
    /// The applied migrations, in number order; also those whose file is gone.
    pub applied: Vec<AppliedStatus>,
    /// The file names that are not applied, in number order.
    pub pending: Vec<String>,
}

/// One row that `PRAGMA foreign_key_check` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// The table of the row.
    pub table: String,
    /// The rowid of the row; `None` for a `WITHOUT ROWID` table.
    pub rowid: Option<i64>,
    /// The table that the row's foreign key points to.
    pub parent: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.rowid {
            Some(rowid) => write!(f, "{} row {rowid} (to {})", self.table, self.parent),
            None => write!(f, "{} (to {})", self.table, self.parent),
        }
    }
}

/// The path of a migration file below the app directory: `migrations/<file>` for the app, else
/// `packages/<package>/migrations/<file>`.
fn file_path(package: &PackageName, file: &str) -> String {
    if package.is_app() { format!("migrations/{file}") } else { format!("packages/{package}/migrations/{file}") }
}

fn violations_text(violations: &[Violation], total: usize) -> String {
    let mut text = violations.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    if total > violations.len() {
        text.push_str(&format!(", and {} more", total - violations.len()));
    }
    text
}

fn files_text(files: &[Applied]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let names: Vec<String> = files.iter().map(|file| format!("{}/{}", file.package, file.name)).collect();
    format!("; the migrations that ran: {}", names.join(", "))
}

/// Why the runner stopped. Every error of `up` and `down` leaves the database as it was, except
/// [`RunError::ConnectionUnusable`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    /// A `.sql` file whose name is not `NNNN_<name>.sql`, or a `.data.ts` file with no `.sql` file of the same name.
    #[error(
        "package {package}: the migration file {file} must be named NNNN_<name>.sql, with four digits and a name of a-z, 0-9 and _ (a data step is NNNN_<name>.data.ts, beside the .sql file of the same name)"
    )]
    BadName {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
    },
    /// Two files with one number.
    #[error("package {package}: the migration files {first} and {second} have the same number")]
    Duplicate {
        /// The package.
        package: PackageName,
        /// The first file.
        first: String,
        /// The second file.
        second: String,
    },
    /// A number is missing from the sequence.
    #[error("package {package}: the migration numbers have a gap: no file has the number {missing}, which comes before {next}")]
    Gap {
        /// The package.
        package: PackageName,
        /// The missing number, with four digits.
        missing: String,
        /// The first file after the gap.
        next: String,
    },
    /// An applied file whose bytes changed.
    #[error(
        "package {package}: the migration {file} was applied and has changed since (its checksum differs); put the file back as it was and write a new migration"
    )]
    ChangedChecksum {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
    },
    /// An applied file that is gone.
    #[error("package {package}: the migration {file} was applied and its file is gone; put it back")]
    AppliedMissing {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
    },
    /// A file that is not applied and sorts before an applied one.
    #[error(
        "package {package}: the migration {file} is not applied and sorts before the applied migration {applied}; give it the next number"
    )]
    OutOfOrder {
        /// The package.
        package: PackageName,
        /// The pending file.
        file: String,
        /// The last applied file.
        applied: String,
    },
    /// A file that is not UTF-8 text.
    #[error("package {package}: the migration {file} is not UTF-8 text")]
    NotUtf8 {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
    },
    /// A file that [`crate::parse`] refuses.
    #[error("package {package}: the migration {file} cannot be read")]
    Parse {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
        /// Why.
        #[source]
        source: FileError,
    },
    /// `down` of a file with no `-- down` section.
    #[error("package {package}: the migration {file} has no \"-- down\" section, so it cannot be reversed; nothing was changed")]
    NoDown {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
    },
    /// `up` or `down` with no runner of data steps, for a migration that has a data step.
    #[error(
        "package {package}: the migration {file} has a data step, and this path has no runner for data steps (they run when the server starts, and in `migrate down`); nothing was changed"
    )]
    NeedsDataStep {
        /// The package.
        package: PackageName,
        /// The file name of the data step.
        file: String,
    },
    /// `down` of a migration whose data step has no `down` function.
    #[error("package {package}: the data step {file} has no `down` function, so its migration cannot be reversed; nothing was changed")]
    NoDataDown {
        /// The package.
        package: PackageName,
        /// The file name of the data step.
        file: String,
    },
    /// A data step failed, ran past its limit or ran out of memory.
    #[error("package {package}: the data step {file} failed: {message}")]
    DataStep {
        /// The package.
        package: PackageName,
        /// The file name of the data step.
        file: String,
        /// The message of the runner, with the mapped stack of a throw.
        message: String,
    },
    /// `down` to a migration that is not applied.
    #[error("package {package}: no applied migration is named {target}")]
    UnknownTarget {
        /// The package.
        package: PackageName,
        /// The name as given.
        target: String,
    },
    /// The SQL of a file failed.
    #[error("package {package}: the migration {file} failed")]
    Sql {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
        /// SQLite's error.
        #[source]
        source: rusqlite::Error,
    },
    /// A package's migration changed, dropped, or added an index or a trigger to a table of core.
    #[error("the migration {} changes the core table {table}; a package cannot change core tables", file_path(.package, .file))]
    CoreTableChanged {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
        /// The core table.
        table: String,
    },
    /// An app file holds a statement other than an add or a drop of an own column of `users`, has a data step, or changed
    /// another object of the database.
    #[error("the migration migrations/{file} of the app: {reason}; an app file may only add or drop its own columns of users")]
    AppFileRefused {
        /// The file name.
        file: String,
        /// Why it is refused.
        reason: String,
    },
    /// A built-in file removed columns of `users` that no built-in file makes: the extra fields of the app.
    #[error(
        "the built-in migration {file} removes the app columns {} of users; this ferrobase binary cannot run on this data directory",
        .columns.join(", ")
    )]
    AppColumnsLost {
        /// The file name.
        file: String,
        /// The lost columns, in name order.
        columns: Vec<String>,
    },
    /// A package's migration changed, dropped, or added an index or a trigger to a table of another package.
    #[error(
        "migration_foreign_table: the migration {} changes the table {table} of the package {owner}; a package changes only its own tables",
        file_path(.package, .file)
    )]
    ForeignTableChanged {
        /// The package of the file.
        package: PackageName,
        /// The file name.
        file: String,
        /// The table.
        table: String,
        /// The package that owns the table.
        owner: PackageName,
    },
    /// A package's migration made, changed or dropped an object whose name is not the package's own.
    #[error(
        "migration_object_name: the migration {} makes, changes or drops the object {object}; a package migration may use only names that start with {package}_ (a name that starts with `_` is private to core and to Rust packages)",
        file_path(.package, .file)
    )]
    ObjectNotOwned {
        /// The package of the file.
        package: PackageName,
        /// The file name.
        file: String,
        /// The name of the object.
        object: String,
    },
    /// The migration of a Rust package made, changed or dropped a private table that the package does not declare.
    #[error(
        "migration_private_table: the migration {} makes the private table {table}, which the package does not declare; add it to private_tables",
        file_path(.package, .file)
    )]
    PrivateTableUndeclared {
        /// The package of the file.
        package: PackageName,
        /// The file name.
        file: String,
        /// The name of the table.
        table: String,
    },
    /// A package's migration made a TEMP table, view, trigger or index.
    #[error(
        "migration_temp_object: the migration {} makes the temporary object {object}; a package migration makes no TEMP object, which would live as long as the connection",
        file_path(.package, .file)
    )]
    TempObject {
        /// The package of the file.
        package: PackageName,
        /// The file name.
        file: String,
        /// The name of the object.
        object: String,
    },
    /// A package's migration made or changed a trigger whose SQL names `audit` (design 4.4 of the audit log, plan risk R7):
    /// only the core writes the audit log.
    #[error(
        "migration_audit_trigger: the migration {} makes the trigger {trigger}, whose SQL names audit; only the core writes the audit log, so a package trigger may not use the name audit (also not for a column)",
        file_path(.package, .file)
    )]
    AuditTrigger {
        /// The package of the file.
        package: PackageName,
        /// The file name.
        file: String,
        /// The name of the trigger.
        trigger: String,
    },
    /// A file step that does not fit the package of its file or the tables after the SQL of its section.
    #[error("package {package}: the migration {file} has the file step \"{step}\", which {reason}; nothing was changed")]
    FileStep {
        /// The package.
        package: PackageName,
        /// The file name.
        file: String,
        /// The line of the step.
        step: String,
        /// Why it does not fit.
        reason: String,
    },
    /// The tables cannot be read, to check the file steps of a migration.
    #[error("cannot read the tables to check the file steps of a migration")]
    StepShape(#[source] ShapeError),
    /// The shape of the core tables cannot be read, to check that a package did not change them.
    #[error("cannot read the core tables to check that no package changes them")]
    CoreShape(#[source] ShapeError),
    /// A statement of [`run_statements`] failed.
    #[error("statement {number} of the migration failed")]
    Statement {
        /// The statement's number, from 1.
        number: usize,
        /// SQLite's error.
        #[source]
        source: rusqlite::Error,
    },
    /// `PRAGMA foreign_key_check` reports rows whose foreign key points to no row. The check runs once,
    /// after every file of the transaction, so it cannot tell which file made the rows.
    #[error("PRAGMA foreign_key_check reports {total} rows whose relation points to no row: {}{}", violations_text(.violations, *.total), files_text(.files))]
    ForeignKeys {
        /// The first rows, at most 10.
        violations: Vec<Violation>,
        /// The number of rows.
        total: usize,
        /// The migration files that ran in the transaction, in order; empty for [`run_statements`].
        files: Vec<Applied>,
    },
    /// The connection is inside a transaction.
    #[error("a migration cannot run inside an open transaction")]
    TransactionOpen,
    /// `PRAGMA foreign_keys = OFF` did not take effect.
    #[error("foreign keys did not turn off before the migration (PRAGMA foreign_keys reads {found}); nothing was run")]
    ForeignKeysNotOff {
        /// The value read back.
        found: i64,
    },
    /// Foreign keys could not be turned on again after the transaction.
    #[error("foreign keys did not turn on again after the migration{}; the connection must not be used", .found.map_or_default(|f| format!(" (PRAGMA foreign_keys reads {f})")))]
    ConnectionUnusable {
        /// The value read back, if it could be read.
        found: Option<i64>,
        /// The error that ended the migration before, if any.
        #[source]
        earlier: Option<Box<RunError>>,
    },
    /// A step of the transaction failed: begin, commit, the ledger, or a pragma.
    #[error("cannot {step}")]
    Step {
        /// The step.
        step: &'static str,
        /// SQLite's error.
        #[source]
        source: rusqlite::Error,
    },
    /// The database id cannot be replaced after a data step; the migration rolls back.
    #[error("cannot replace the database id after a data step")]
    DatabaseId(#[source] ferrobase_data::DatabaseIdError),
    /// The migrations directory cannot be read.
    #[error("cannot read the migrations directory {}", dir.display())]
    ReadDir {
        /// The directory.
        dir: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// A migration file cannot be read.
    #[error("cannot read the migration file {}", path.display())]
    ReadFile {
        /// The file.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The migrations directory or a file in it is a link that leaves the package directory, or leads nowhere.
    #[error(
        "{} is {}; a migration file stays inside the package directory {}",
        path.display(),
        if *dangling { "a dangling link (it leads nowhere)" } else { "a link that leads out of the package directory" },
        package_dir.display()
    )]
    LinkOutside {
        /// The directory or file.
        path: PathBuf,
        /// The canonical directory of the package.
        package_dir: PathBuf,
        /// True when the link leads to nothing.
        dangling: bool,
    },
    /// The ledger `_migrations` has no `down` column: it is the ledger of an older Ferrobase.
    #[error(
        "the migration ledger _migrations has no down column: this data directory is older than the ledger of this version of Ferrobase, which has no upgrade path; delete the data directory and start again; nothing was changed"
    )]
    LedgerOldFormat,
    /// The ledger has rows and none of the built-in package `ferrobase`: an older Ferrobase made it, whose built-in package
    /// was named `core`.
    #[error(
        "the migration ledger _migrations has rows but none of the built-in package ferrobase: this data directory was made by an older Ferrobase, which named it core; there is no upgrade path; use a fresh data directory; nothing was changed"
    )]
    LedgerOldBuiltinName,
    /// An applied migration has no down text in the ledger, so it cannot be reversed.
    #[error("package {package}: the applied migration {name} has no down section, so it cannot be reversed; nothing was changed")]
    Irreversible {
        /// The package.
        package: PackageName,
        /// The file name.
        name: String,
    },
    /// The applied files of a package are not a prefix of the older files that a downgrade goes back to.
    #[error(
        "package {package}: the older version has a different migration {file} than the one that was applied, so the database cannot go back to it; nothing was changed"
    )]
    DowngradeDiverged {
        /// The package.
        package: PackageName,
        /// The file of the older version that differs from the applied file (or is missing from the ledger).
        file: String,
    },
    /// The ledger is not what the plan read: another operation changed it.
    #[error("the migration ledger changed since the plan was made; nothing was changed")]
    PlanStale,
    /// The clean-up of the caller (`also_before_ups` or `also_after_ups`) refused; the text is its code.
    #[error("the operation was refused: {0}; nothing was changed")]
    Also(String),
    /// An uninstall of a package with a file whose ledger row has no down text.
    #[error(
        "package {package}: the applied migrations {} have no down section, so the package cannot be uninstalled; nothing was changed",
        .files.join(", ")
    )]
    UninstallNeedsDown {
        /// The package.
        package: PackageName,
        /// The files with no down text.
        files: Vec<String>,
    },
    /// After the downs of an uninstall, the database still has an object of the package.
    #[error("package {package}: the uninstall left these objects of the package: {}; nothing was changed", .names.join(", "))]
    UninstallLeftObjects {
        /// The package.
        package: PackageName,
        /// The names of the objects.
        names: Vec<String>,
    },
}

impl RunError {
    /// The code of the error: a short, stable text in snake case, one for each variant.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            RunError::BadName { .. } => "bad_name",
            RunError::Duplicate { .. } => "duplicate",
            RunError::Gap { .. } => "gap",
            RunError::ChangedChecksum { .. } => "changed_checksum",
            RunError::AppliedMissing { .. } => "applied_missing",
            RunError::OutOfOrder { .. } => "out_of_order",
            RunError::NotUtf8 { .. } => "not_utf8",
            RunError::Parse { .. } => "parse",
            RunError::NoDown { .. } => "no_down",
            RunError::NeedsDataStep { .. } => "needs_data_step",
            RunError::NoDataDown { .. } => "no_data_down",
            RunError::DataStep { .. } => "data_step",
            RunError::UnknownTarget { .. } => "unknown_target",
            RunError::Sql { .. } => "sql",
            RunError::CoreTableChanged { .. } => "core_table_changed",
            RunError::AppFileRefused { .. } => "app_file_refused",
            RunError::AppColumnsLost { .. } => "app_columns_lost",
            RunError::ForeignTableChanged { .. } => "foreign_table_changed",
            RunError::ObjectNotOwned { .. } => "object_not_owned",
            RunError::PrivateTableUndeclared { .. } => "private_table_undeclared",
            RunError::TempObject { .. } => "temp_object",
            RunError::AuditTrigger { .. } => "audit_trigger",
            RunError::FileStep { .. } => "file_step",
            RunError::StepShape(_) => "step_shape",
            RunError::CoreShape(_) => "core_shape",
            RunError::Statement { .. } => "statement",
            RunError::ForeignKeys { .. } => "foreign_keys",
            RunError::TransactionOpen => "transaction_open",
            RunError::ForeignKeysNotOff { .. } => "foreign_keys_not_off",
            RunError::ConnectionUnusable { .. } => "connection_unusable",
            RunError::Step { .. } => "step",
            RunError::DatabaseId(_) => "database_id",
            RunError::ReadDir { .. } => "read_dir",
            RunError::ReadFile { .. } => "read_file",
            RunError::LinkOutside { .. } => "link_outside",
            RunError::LedgerOldFormat => "ledger_old_format",
            RunError::LedgerOldBuiltinName => "ledger_old_builtin_name",
            RunError::Irreversible { .. } => "irreversible_migration",
            RunError::DowngradeDiverged { .. } => "downgrade_diverged",
            RunError::PlanStale => "plan_stale",
            RunError::Also(_) => "operation_also",
            RunError::UninstallNeedsDown { .. } => "uninstall_needs_down",
            RunError::UninstallLeftObjects { .. } => "uninstall_left_objects",
        }
    }
}

fn step(step: &'static str) -> impl Fn(rusqlite::Error) -> RunError {
    move |source| RunError::Step { step, source }
}

/// The lower-case hex SHA-256 of the bytes: the checksum that the ledger records.
#[must_use]
pub fn checksum(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The number of `NNNN_<name>.sql`, or `None` for another name.
fn number_of(file: &str) -> Option<u32> {
    let stem = file.strip_suffix(".sql")?;
    let (digits, name) = stem.split_at_checked(4)?;
    let name = name.strip_prefix('_')?;
    let valid = digits.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if valid { digits.parse().ok() } else { None }
}

/// One applied row of the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    /// The package.
    pub package: String,
    /// The file name, such as `0001_init.sql`.
    pub name: String,
    /// The checksum of the file (see [`file_checksum`]).
    pub checksum: String,
    /// The time of the apply, in milliseconds since the epoch.
    pub applied_at: i64,
    /// The exact text of the `-- down` section of the file, or `None` when the file had none.
    pub down: Option<String>,
    /// The stored module of the `down` of the data step, or `None` when the step has no `down` (or the file no step).
    pub down_step: Option<String>,
    /// True when the migration has a data step.
    pub data_step: bool,
}

/// Each row of the ledger, ordered by package and name. No ledger table gives an empty list.
///
/// # Errors
///
/// [`RunError::LedgerOldFormat`] for a ledger with no `down` column, and [`RunError::Step`].
pub fn ledger(conn: &Connection) -> Result<Vec<LedgerEntry>, RunError> {
    let exists: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_migrations')", [], |r| r.get(0))
        .map_err(step("read the migration ledger"))?;
    if !exists {
        return Ok(Vec::new());
    }
    // A ledger of an older Ferrobase has no `down` column: its rows cannot be reversed, so no path may run on it.
    let current: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info('_migrations') WHERE name = 'down')", [], |r| r.get(0))
        .map_err(step("read the columns of the migration ledger"))?;
    if !current {
        return Err(RunError::LedgerOldFormat);
    }
    conn.prepare("SELECT package, name, checksum, applied_at, down, down_step, data_step FROM _migrations ORDER BY package, name")
        .and_then(|mut statement| {
            statement
                .query_map([], |r| {
                    Ok(LedgerEntry {
                        package: r.get(0)?,
                        name: r.get(1)?,
                        checksum: r.get(2)?,
                        applied_at: r.get(3)?,
                        down: r.get(4)?,
                        down_step: r.get(5)?,
                        data_step: r.get::<_, i64>(6)? != 0,
                    })
                })?
                .collect()
        })
        .map_err(step("read the migration ledger _migrations"))
}

/// One row of the ledger.
struct LedgerRow {
    name: String,
    checksum: String,
    applied_at: i64,
}

/// The ledger rows by package. No ledger table means nothing is applied.
fn read_ledger(conn: &Connection) -> Result<BTreeMap<String, Vec<LedgerRow>>, RunError> {
    let mut by_package: BTreeMap<String, Vec<LedgerRow>> = BTreeMap::new();
    for entry in ledger(conn)? {
        by_package.entry(entry.package).or_default().push(LedgerRow {
            name: entry.name,
            checksum: entry.checksum,
            applied_at: entry.applied_at,
        });
    }
    Ok(by_package)
}

/// Refuses a ledger that an older Ferrobase made: it has rows, and none of them is of the built-in package
/// `ferrobase`, while the run has the built-in set with at least one file. The value `core` cannot mark such a ledger,
/// because `core` is now a valid package name; but the built-in files always run first, in the same transaction as the
/// first package file, so a ledger of this version with any row has rows of `ferrobase`. A run with no built-in set, or
/// an empty one, is a test of the runner on package rows alone, and is not refused.
fn refuse_old_builtin<'a>(ledger_packages: impl IntoIterator<Item = &'a str>, builtin: Option<&PackageMigrations>) -> Result<(), RunError> {
    if !builtin.is_some_and(|set| set.package.is_builtin() && !set.files.is_empty()) {
        return Ok(());
    }
    let mut has_rows = false;
    for package in ledger_packages {
        if package == ferrobase_data::BUILTIN_PACKAGE {
            return Ok(());
        }
        has_rows = true;
    }
    if has_rows { Err(RunError::LedgerOldBuiltinName) } else { Ok(()) }
}

/// The built-in set of the packages of a run, if it has one.
fn builtin_of(packages: &[PackageMigrations]) -> Option<&PackageMigrations> {
    packages.iter().find(|migrations| migrations.package.is_builtin())
}

/// Refuses a ledger that an older Ferrobase made ([`RunError::LedgerOldBuiltinName`]), for a caller that reads the ledger
/// itself before it calls the runner and always runs with the built-in set: a ledger with rows and none of the built-in
/// package `ferrobase`. No ledger table, or an empty one, passes.
///
/// # Errors
///
/// [`RunError::LedgerOldBuiltinName`], [`RunError::LedgerOldFormat`] and [`RunError::Step`].
pub fn refuse_old_builtin_ledger(conn: &Connection) -> Result<(), RunError> {
    // Full rows through `ledger` on purpose: a ledger of the older format then gives its own clear code too.
    let rows = ledger(conn)?;
    if rows.is_empty() || rows.iter().any(|row| row.package == ferrobase_data::BUILTIN_PACKAGE) {
        Ok(())
    } else {
        Err(RunError::LedgerOldBuiltinName)
    }
}

/// A file of a package that passed the checks of [`plan`].
struct Checked<'a> {
    file: &'a MigrationFile,
    number: u32,
    applied: bool,
}

/// Checks the files of one package against the ledger: names, numbers, checksums and order. The
/// result is in number order.
fn plan<'a>(migrations: &'a PackageMigrations, ledger: &BTreeMap<String, Vec<LedgerRow>>) -> Result<Vec<Checked<'a>>, RunError> {
    let package = &migrations.package;
    let mut files = Vec::new();
    for file in &migrations.files {
        let number = number_of(&file.name).ok_or_else(|| RunError::BadName { package: package.clone(), file: file.name.clone() })?;
        files.push(Checked { file, number, applied: false });
    }
    files.sort_by(|a, b| (a.number, &a.file.name).cmp(&(b.number, &b.file.name)));
    for pair in files.windows(2) {
        if pair[0].number == pair[1].number {
            return Err(RunError::Duplicate {
                package: package.clone(),
                first: pair[0].file.name.clone(),
                second: pair[1].file.name.clone(),
            });
        }
    }
    for (index, checked) in files.iter().enumerate() {
        let expected = u32::try_from(index + 1).unwrap_or(u32::MAX);
        if checked.number != expected {
            return Err(RunError::Gap { package: package.clone(), missing: format!("{expected:04}"), next: checked.file.name.clone() });
        }
    }
    let rows = ledger.get(package.as_str()).map_or_default(Vec::as_slice);
    for row in rows {
        let Some(checked) = files.iter_mut().find(|checked| checked.file.name == row.name) else {
            return Err(RunError::AppliedMissing { package: package.clone(), file: row.name.clone() });
        };
        if file_checksum(checked.file) != row.checksum {
            return Err(RunError::ChangedChecksum { package: package.clone(), file: row.name.clone() });
        }
        checked.applied = true;
    }
    if let Some(last) = files.iter().rev().find(|checked| checked.applied)
        && let Some(pending) = files.iter().find(|checked| !checked.applied && checked.number < last.number)
    {
        return Err(RunError::OutOfOrder { package: package.clone(), file: pending.file.name.clone(), applied: last.file.name.clone() });
    }
    Ok(files)
}

/// The statements of a file, or the error that names it.
fn parsed(package: &PackageName, file: &MigrationFile) -> Result<crate::ParsedMigration, RunError> {
    let text = std::str::from_utf8(&file.bytes).map_err(|_| RunError::NotUtf8 { package: package.clone(), file: file.name.clone() })?;
    parse(text).map_err(|source| RunError::Parse { package: package.clone(), file: file.name.clone(), source })
}

/// The text of the `-- down` section of a file, as the ledger keeps it.
fn stored_down(package: &PackageName, file: &MigrationFile) -> Result<Option<String>, RunError> {
    let text = std::str::from_utf8(&file.bytes).map_err(|_| RunError::NotUtf8 { package: package.clone(), file: file.name.clone() })?;
    down_section(text).map_err(|source| RunError::Parse { package: package.clone(), file: file.name.clone(), source })
}

/// Core first, then the app (its files add the extra fields of `users`, which a package file may read), then the packages
/// in the order that the caller gives: a stable partition, no sort. The order is the caller's, because only the caller
/// knows the dependencies of the packages.
fn ordered(packages: &[PackageMigrations]) -> Vec<&PackageMigrations> {
    let (core, rest): (Vec<_>, Vec<_>) = packages.iter().partition(|migrations| migrations.package.is_builtin());
    let (app, others): (Vec<_>, Vec<_>) = rest.into_iter().partition(|migrations| migrations.package.is_app());
    core.into_iter().chain(app).chain(others).collect()
}

fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// One file to run, with its statements.
struct Work {
    package: PackageName,
    name: String,
    checksum: String,
    statements: Vec<String>,
    /// The file steps of the section, run right after its statements (see [`crate::FileStep`]).
    file_steps: Vec<FileStep>,
    /// The file name of the data step of the migration, when it has one.
    data_step: Option<String>,
    /// The text of the `-- down` section of the file, which the ledger keeps (`None` for a file with none, and for a down).
    down: Option<String>,
    /// The private tables of the package (see [`PackageMigrations::private_tables`]).
    private_tables: Option<BTreeSet<String>>,
    /// True for a file that runs up (and is recorded in the ledger); false for a down (its row is deleted).
    up: bool,
    /// The stored module of the `down` of the data step, for a down that runs from the ledger.
    stored_step: Option<String>,
}

impl Work {
    fn applied(&self) -> Applied {
        Applied { package: self.package.clone(), name: self.name.clone(), data_step: self.data_step.is_some() }
    }

    /// The name of the migration for a data step: the file name without `.sql`.
    fn stem(&self) -> &str {
        self.name.strip_suffix(".sql").unwrap_or(&self.name)
    }

    /// The stored module of the `down` of the data step, for the ledger. `None` when the migration has no step, or its
    /// step has no `down`. A step that has a `down` must give its module: a ledger row with no module could not be
    /// reversed once the files are gone.
    fn module_to_store(&self, steps: &dyn DataStep) -> Result<Option<String>, RunError> {
        let Some(file) = &self.data_step else {
            return Ok(None);
        };
        if !steps.has_down(&self.package, self.stem()) {
            return Ok(None);
        }
        steps.down_code(&self.package, self.stem()).map(Some).ok_or_else(|| RunError::DataStep {
            package: self.package.clone(),
            file: file.clone(),
            message: "the step has a down and no stored module".to_string(),
        })
    }

    /// Runs the data step in `direction`, and maps its failure to the error that names the package and the file.
    ///
    /// A step that replaced the authorizer of the connection (the chain, with `guard` in it) fails the run: the
    /// chain is made again with no layer, as the open of a connection makes it.
    fn run_step(
        &self,
        conn: &Connection,
        steps: &mut dyn DataStep,
        direction: Direction,
        guard: Option<&WriteGuard>,
    ) -> Result<(), RunError> {
        let Some(file) = &self.data_step else {
            return Ok(());
        };
        let failed = |message: String| RunError::DataStep { package: self.package.clone(), file: file.clone(), message };
        let result = match (&self.stored_step, direction) {
            (Some(code), Direction::Down) => steps.run_stored(conn, &self.package, self.stem(), code),
            _ => steps.run(conn, &self.package, self.stem(), direction),
        };
        let alive = match guard.map(|guard| guard.alive(conn)).transpose() {
            Ok(alive) => alive.unwrap_or(true),
            Err(error) => return Err(failed(format!("cannot check that the guard of the migration is still on the connection: {error}"))),
        };
        if !alive {
            // The chain is made again with no layer, as the open of a connection makes it. A layer that the connection
            // had before the migration is gone with the swap: only a Rust `DataStep` can swap (a JS step cannot reach the
            // authorizer), and the run fails, so the caller opens its connection again.
            ferrobase_data::authorizer::install(conn, Vec::new());
            return Err(failed(
                "a data step must not set the authorizer of the connection: it would remove the guard of the migration".into(),
            ));
        }
        result.map_err(failed)
    }
}

/// What the built-in files make, run alone in a scratch in-memory database.
struct Core {
    /// The names of the tables.
    tables: BTreeSet<String>,
    /// The lower-case columns of `users` that any built-in file makes (also one that a later file drops): each other
    /// column of `users` is an extra field of the app.
    users_columns: BTreeSet<String>,
}

/// The [`Core`] of the built-in files of `packages`; `None` when `packages` has no built-in set.
fn builtin_core(packages: &[PackageMigrations]) -> Result<Option<Core>, RunError> {
    let Some(core) = packages.iter().find(|migrations| migrations.package.is_builtin()) else {
        return Ok(None);
    };
    let scratch = ferrobase_data::connection::open_in_memory().map_err(step("open a scratch database for the core tables"))?;
    let mut users_columns = BTreeSet::new();
    for file in &core.files {
        for statement in parsed(&core.package, file)?.up {
            scratch.execute_batch(&statement).map_err(|source| RunError::Sql {
                package: core.package.clone(),
                file: file.name.clone(),
                source,
            })?;
        }
        users_columns.extend(users_columns_of(&scratch)?);
    }
    let tables = read_shape(&scratch).map_err(RunError::CoreShape)?.tables.into_keys().collect();
    Ok(Some(Core { tables, users_columns }))
}

/// The lower-case column names of `users`; none when the table does not exist.
fn users_columns_of(conn: &Connection) -> Result<BTreeSet<String>, RunError> {
    conn.prepare("SELECT name FROM pragma_table_info(?1)")
        .and_then(|mut statement| {
            statement.query_map([USERS_TABLE], |row| row.get::<_, String>(0)).and_then(|rows| {
                rows.map(|name| name.map(|name| name.to_ascii_lowercase())).collect::<rusqlite::Result<BTreeSet<String>>>()
            })
        })
        .map_err(step("read the columns of users"))
}

/// Refuses an app file that the checks of [`crate::app_users`] refuse: a data step, or a statement that is no add or drop
/// of an own column of `users`. It runs before the migration transaction opens. The built-in set is needed to know the
/// built-in columns, so an app file with no built-in set is refused.
fn refuse_app_work(work: &[Work], core: Option<&Core>) -> Result<(), RunError> {
    for item in work.iter().filter(|item| item.package.is_app()) {
        if item.data_step.is_some() {
            return Err(app_data_step_refused(&item.name));
        }
        let Some(core) = core else {
            return Err(RunError::AppFileRefused {
                file: item.name.clone(),
                reason: "the built-in migrations are needed to check it".to_string(),
            });
        };
        check_app_section(&item.name, &item.statements, &core.users_columns)?;
    }
    Ok(())
}

/// The refusal of an app file with a data step: an app file only adds or drops columns of `users`. The down paths give it
/// before their own data-step checks (`NeedsDataStep`, `Irreversible`), so that an app file never reaches them.
fn app_data_step_refused(file: &str) -> RunError {
    RunError::AppFileRefused { file: file.to_string(), reason: "it has a data step".to_string() }
}

/// One object of `sqlite_schema`: a table, an index, a trigger or a view.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SchemaRow {
    /// `table`, `index`, `trigger` or `view`.
    kind: String,
    name: String,
    /// The table that the object is on (its own name for a table, a view and a virtual table).
    table: String,
    /// The stored SQL; `None` for the index of a constraint.
    sql: Option<String>,
    /// True for an object of the TEMP schema of the connection.
    temp: bool,
}

/// Every object of the database, by (schema, type, lower-case name): the objects of `main` and of the TEMP schema. The `_`
/// tables are in it: the shape does not read them.
type Snapshot = BTreeMap<(String, String), SchemaRow>;

fn snapshot(conn: &Connection) -> Result<Snapshot, RunError> {
    let mut all = Snapshot::new();
    // Two constant statements: the TEMP schema is a schema of its own, and a TEMP trigger can sit on a table of `main`.
    for (temp, sql) in
        [(false, "SELECT type, name, tbl_name, sql FROM sqlite_schema"), (true, "SELECT type, name, tbl_name, sql FROM sqlite_temp_schema")]
    {
        let rows: Vec<SchemaRow> = conn
            .prepare(sql)
            .and_then(|mut statement| {
                statement
                    .query_map([], |r| Ok(SchemaRow { kind: r.get(0)?, name: r.get(1)?, table: r.get(2)?, sql: r.get(3)?, temp }))?
                    .collect()
            })
            .map_err(step("read the objects of the database"))?;
        for row in rows {
            let schema = if temp { "temp " } else { "" };
            all.insert((format!("{schema}{}", row.kind), row.name.to_ascii_lowercase()), row);
        }
    }
    Ok(all)
}

/// How an object differs between two snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    Changed,
    Removed,
}

/// The objects that differ between two snapshots: a new or a changed object as it is after, a removed one as it was.
fn changed_rows<'a>(before: &'a Snapshot, after: &'a Snapshot) -> Vec<(&'a SchemaRow, Change)> {
    let mut changed: Vec<(&SchemaRow, Change)> = Vec::new();
    for (key, row) in after {
        match before.get(key) {
            None => changed.push((row, Change::Added)),
            Some(old) if old != row => changed.push((row, Change::Changed)),
            Some(_) => {}
        }
    }
    changed.extend(before.iter().filter(|(key, _)| !after.contains_key(*key)).map(|(_, row)| (row, Change::Removed)));
    changed
}

/// A table name as SQLite resolves it: with no `main.` or `temp.` in front, in lower case. The name of a table is an SQL
/// identifier, so `Notes_Notes` and `notes_notes` are one table.
fn plain_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    lower.strip_prefix("main.").or_else(|| lower.strip_prefix("temp.")).unwrap_or(&lower).to_string()
}

/// The table that a name belongs to: a search object (`_<table>:fts…`) belongs to its table.
fn subject(table: &str) -> String {
    let plain = plain_name(table);
    match plain.strip_prefix('_').and_then(|rest| rest.split_once(':')) {
        Some((base, _)) => base.to_string(),
        None => plain,
    }
}

/// True for a name that starts with `_` and is no search object: the private tables of core and of Rust packages.
fn is_private(name: &str) -> bool {
    name.starts_with('_') && !name.contains(':')
}

/// What the migration file of `package` did to the objects of core and of the other packages, and to the names that
/// it does not own: the first violation of the rows that changed, or `None`.
fn first_violation(
    (package, file): (&PackageName, &str),
    run: &BTreeSet<PackageName>,
    core: &BTreeSet<String>,
    private_tables: Option<&BTreeSet<String>>,
    changed: &[(&SchemaRow, Change)],
) -> Option<RunError> {
    // An app file adds and drops the extra fields of `users.ts`: it changes the table row of `users` and nothing else.
    if package.is_app() {
        let other = changed.iter().find(|(row, change)| {
            !(*change == Change::Changed && !row.temp && row.kind == "table" && plain_name(&row.name) == USERS_TABLE)
        });
        return other.map(|(row, _)| RunError::AppFileRefused {
            file: file.to_string(),
            reason: format!("it changes the {} {}, not only the table users", row.kind, row.name),
        });
    }
    let foreign = |table: &str, owner: PackageName| RunError::ForeignTableChanged {
        package: package.clone(),
        file: file.to_string(),
        table: table.to_string(),
        owner,
    };
    let not_owned =
        |object: &str| RunError::ObjectNotOwned { package: package.clone(), file: file.to_string(), object: object.to_string() };
    let own_prefix = format!("{package}_");
    for (row, change) in changed {
        let added = *change == Change::Added;
        if row.temp && added {
            return Some(RunError::TempObject { package: package.clone(), file: file.to_string(), object: row.name.clone() });
        }
        // The authorizer of the writer refuses such a trigger's write when it fires; this refuses it at the migration.
        if row.kind == "trigger" && *change != Change::Removed && row.sql.as_deref().is_some_and(names_audit) {
            return Some(RunError::AuditTrigger { package: package.clone(), file: file.to_string(), trigger: row.name.clone() });
        }
        let name = plain_name(&row.name);
        if name.starts_with("sqlite_") {
            continue;
        }
        let table = subject(&row.table);
        if core.contains(&table) {
            return Some(RunError::CoreTableChanged { package: package.clone(), file: file.to_string(), table });
        }
        let other = |text: &str| ferrobase_data::table_owner(text, run).filter(|owner| *owner != package).cloned();
        if let Some(owner) = other(&table) {
            return Some(foreign(&table, owner));
        }
        // The generator names an index `ix_<table>:<column>` and a search object `_<table>:fts…`.
        let stem = name.strip_prefix("ix_").unwrap_or(&name);
        let stem = stem.strip_prefix('_').unwrap_or(stem);
        if let Some(owner) = other(&name).or_else(|| other(stem)) {
            return Some(foreign(&name, owner));
        }
        if is_private(&name) || is_private(&table) {
            let Some(declared) = private_tables else {
                return Some(not_owned(if is_private(&name) { &name } else { &table }));
            };
            // A declared table, and an index or a trigger on it, is the package's own.
            if declared.contains(&name) || declared.contains(&table) {
                continue;
            }
            let rest: Vec<&String> = [&name, &table].into_iter().filter(|object| is_private(object)).collect();
            // A `_` name of core or of another package stays refused, also when a name of the package is beside it.
            if let Some(other) = rest.iter().find(|object| !object.starts_with(&format!("_{own_prefix}"))) {
                return Some(not_owned(other));
            }
            return rest.first().map(|object| RunError::PrivateTableUndeclared {
                package: package.clone(),
                file: file.to_string(),
                table: (*object).clone(),
            });
        }
        if added && !stem.starts_with(&own_prefix) {
            return Some(not_owned(&name));
        }
    }
    None
}

/// True when the SQL text `sql` names `audit` (the built-in table of the audit log) as an identifier in any letter case:
/// a bare word, or one quoted with `"`, `` ` `` or `[]`. Text in a string literal or in a comment does not count. A column
/// or an alias named `audit` counts too: the check reads words, not the grammar, and refuses rather than misses.
fn names_audit(sql: &str) -> bool {
    let audit = ferrobase_data::audit::AUDIT_COLLECTION;
    let bytes = sql.as_bytes();
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80;
    // The end of a quoted run that starts at `start` with `quote` and ends at `close`, where a doubled close is a close
    // inside the run, and its text.
    let quoted = |start: usize, close: u8| -> (usize, String) {
        let mut text = Vec::new();
        let mut at = start + 1;
        while at < bytes.len() {
            if bytes[at] == close {
                if close != b']' && bytes.get(at + 1) == Some(&close) {
                    text.push(close);
                    at += 2;
                    continue;
                }
                return (at + 1, String::from_utf8_lossy(&text).into_owned());
            }
            text.push(bytes[at]);
            at += 1;
        }
        (bytes.len(), String::from_utf8_lossy(&text).into_owned())
    };
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\'' => at = quoted(at, b'\'').0,
            b'"' | b'`' | b'[' => {
                let close = if bytes[at] == b'[' { b']' } else { bytes[at] };
                let (end, text) = quoted(at, close);
                if text.eq_ignore_ascii_case(audit) {
                    return true;
                }
                at = end;
            }
            b'-' if bytes.get(at + 1) == Some(&b'-') => {
                at = bytes[at..].iter().position(|byte| *byte == b'\n').map_or(bytes.len(), |offset| at + offset);
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = sql[at + 2..].find("*/").map_or(bytes.len(), |offset| at + 2 + offset + 2);
            }
            byte if word(byte) => {
                let end = bytes[at..].iter().position(|byte| !word(*byte)).map_or(bytes.len(), |offset| at + offset);
                if sql.get(at..end).is_some_and(|text| text.eq_ignore_ascii_case(audit)) {
                    return true;
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    false
}

/// The table that a rebuild's temporary table `_new_<table>` stands for (see `generate`): the rebuild fills it, renames
/// it to `<table>` and so leaves no `_` table. Any other name is as it is.
fn rebuilt(table: &str) -> &str {
    let lower_prefix = table.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("_new_"));
    if lower_prefix { &table[5..] } else { table }
}

/// True for the table of the schema of `main` or of the TEMP schema, under any of its names.
fn is_schema_table(table: &str) -> bool {
    ["sqlite_master", "sqlite_schema", "sqlite_temp_master", "sqlite_temp_schema"].iter().any(|name| table.eq_ignore_ascii_case(name))
}

/// True for a statement that starts as a statement that writes rows (`INSERT`, `UPDATE`, `DELETE`, `REPLACE`, or a `WITH`).
fn writes_rows(statement: &str) -> bool {
    let mut rest = statement.trim_start();
    // A comment in front of the statement.
    while let Some(comment) = rest.strip_prefix("--") {
        rest = comment.split_once('\n').map_or("", |(_, after)| after).trim_start();
    }
    let word: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
    ["insert", "update", "delete", "replace", "with"].iter().any(|keyword| word.eq_ignore_ascii_case(keyword))
}

/// True for a pragma that only reads: the shape of a table (the argument is its name), a check of the file, or a value
/// with no argument. The engine runs some of them itself (FTS5 reads `data_version` and runs `quick_check`).
fn read_only_pragma(name: &str, value: Option<&str>) -> bool {
    const SHAPE: &[&str] =
        &["table_info", "table_xinfo", "table_list", "index_list", "index_info", "index_xinfo", "foreign_key_list", "foreign_key_check"];
    const CHECK: &[&str] = &["quick_check", "integrity_check"];
    const VALUE: &[&str] = &["data_version", "user_version", "schema_version", "recursive_triggers", "foreign_keys", "query_only"];
    let name = name.to_ascii_lowercase();
    SHAPE.contains(&name.as_str()) || CHECK.contains(&name.as_str()) || (value.is_none() && VALUE.contains(&name.as_str()))
}

/// Refuses a statement that writes the rows of a table of another package of the run, while the statements of a
/// migration file run. A table of core, of no package of the run, and of the package itself is fine.
///
/// It is a layer of the authorizer chain of the connection ([`ferrobase_data::authorizer`]), so it composes with the
/// layers of the connection and leaves them as they were when it drops. A data step that sets an authorizer of its own
/// replaces the whole chain, and the guard with it: [`WriteGuard::alive`] sees that, and the step is refused.
struct WriteGuard {
    /// The number of actions that the layer has seen.
    seen: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    _layer: ferrobase_data::authorizer::Pushed,
}

impl WriteGuard {
    /// `tables` is false for a statement that does not write rows: a DDL statement also reports a delete or an update of
    /// its own table, which the shape check judges, so only the pragma rule holds for it.
    fn install(package: &PackageName, run: &BTreeSet<PackageName>, tables: bool) -> WriteGuard {
        use rusqlite::hooks::AuthAction;
        let package = package.clone();
        let run = run.clone();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = seen.clone();
        let layer = ferrobase_data::authorizer::push(Box::new(move |context: &rusqlite::hooks::AuthContext<'_>| {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match context.action {
                // The runner manages the pragmas. A flag pragma takes effect while the statement is prepared, also behind
                // `EXPLAIN`, so a check of the first word of the statement is not enough: the authorizer sees them all.
                AuthAction::Pragma { pragma_name, pragma_value } if !read_only_pragma(pragma_name, pragma_value) => {
                    Err(format!("the migration of {package} may not run PRAGMA {pragma_name}"))
                }
                // The schema tables are written by the DDL that the shape check judges. Any other `sqlite_` table
                // (`sqlite_sequence`, `sqlite_stat1`) belongs to the engine, and no package file writes it.
                AuthAction::Insert { table_name } | AuthAction::Delete { table_name } | AuthAction::Update { table_name, .. }
                    if tables
                        && !is_schema_table(table_name)
                        && (table_name.to_ascii_lowercase().starts_with("sqlite_")
                            || ferrobase_data::table_owner(rebuilt(table_name), &run).is_none_or(|owner| *owner != package)) =>
                {
                    Err(format!("the migration of {package} may write only the tables of {package}, not {table_name}"))
                }
                _ => Ok(()),
            }
        }));
        WriteGuard { seen, _layer: layer }
    }

    /// True when the chain of `conn` still asks the layer: a prepare of a constant `SELECT` reaches it.
    ///
    /// # Errors
    /// A prepare that fails says nothing about the chain, so its error is given and not read as a swapped authorizer.
    fn alive(&self, conn: &Connection) -> Result<bool, rusqlite::Error> {
        let before = self.seen.load(std::sync::atomic::Ordering::Relaxed);
        conn.prepare("SELECT 1")?;
        Ok(self.seen.load(std::sync::atomic::Ordering::Relaxed) > before)
    }
}

/// Runs the statements of each file and records it in (or removes it from) the ledger, in one
/// transaction with the foreign-key procedure. A package file (not core's) is held to these rules: it changes no
/// table of core (`builtin_core`) or of another package of `run`, makes, changes or drops no `_` table, makes only
/// objects with names of its own package, and writes no rows of another package. An app file changes only the table
/// `users`, and a built-in file that runs up keeps each app column of `users`.
fn run_files(
    conn: &Connection,
    work: &[Work],
    core: Option<&Core>,
    run: &BTreeSet<PackageName>,
    steps: &mut dyn DataStep,
) -> Result<(), RunError> {
    let files: Vec<Applied> = work.iter().map(Work::applied).collect();
    in_migration_transaction(conn, &files, |conn| {
        conn.execute_batch(LEDGER).map_err(step("create the migration ledger"))?;
        let audit_rows = run_items(conn, work, core, run, steps)?;
        // A file that runs down (`down`), or audit rows of a dropped collection: the raise is inside the migration
        // transaction, not after its commit.
        raise_after_unstamped(conn, work.iter().any(|item| !item.up) || audit_rows > 0)?;
        replace_id_after_steps(conn, work.iter().any(|item| item.data_step.is_some()))
    })
}

/// Runs the files of `work` in order inside the open migration transaction: a file that runs up is recorded in the
/// ledger, a file that runs down has its row deleted. The rules of [`run_files`] hold for each file. A package file that
/// drops or renames the table of one of its collections deletes the audit rows of that collection
/// ([`delete_dropped_audit`]). Gives the count of the deleted audit rows: the caller raises when it is not 0.
fn run_items(
    conn: &Connection,
    work: &[Work],
    core_set: Option<&Core>,
    run: &BTreeSet<PackageName>,
    steps: &mut dyn DataStep,
) -> Result<u64, RunError> {
    let mut audit_rows = 0;
    let applied_at = now_ms();
    let core: BTreeSet<String> = core_set.iter().flat_map(|core| &core.tables).map(|table| table.to_ascii_lowercase()).collect();
    let builtin_columns = core_set.map(|core| &core.users_columns);
    // The objects of the database before the next package file. Core's files come first and are not checked, so
    // it is read before the first package file; the objects after a file are the objects before the next one.
    let mut before: Option<Snapshot> = None;
    for item in work {
        let held = !item.package.is_builtin();
        if held && before.is_none() {
            before = Some(snapshot(conn)?);
        }
        // The `down` of a data step runs before the SQL down section: it reads the columns that the section drops.
        if !item.up {
            let guard = held.then(|| WriteGuard::install(&item.package, run, true));
            item.run_step(conn, steps, Direction::Down, guard.as_ref())?;
        }
        // The extra fields of the app before a built-in file that runs up: the columns of `users` that no built-in file
        // makes. A built-in file that drops or rebuilds `users` must keep them.
        let app_columns: BTreeSet<String> = match builtin_columns {
            Some(builtin) if item.up && item.package.is_builtin() => {
                users_columns_of(conn)?.into_iter().filter(|column| !builtin.contains(column)).collect()
            }
            _ => BTreeSet::new(),
        };
        let failed = |source| RunError::Sql { package: item.package.clone(), file: item.name.clone(), source };
        for statement in &item.statements {
            // Each statement of a package file has the guard: it refuses a pragma, and a statement that writes rows
            // refuses the rows of a table that the package does not own.
            let _guard = held.then(|| WriteGuard::install(&item.package, run, writes_rows(statement)));
            conn.execute_batch(statement).map_err(failed)?;
        }
        if !app_columns.is_empty() {
            let now = users_columns_of(conn)?;
            let columns: Vec<String> = app_columns.difference(&now).cloned().collect();
            if !columns.is_empty() {
                return Err(RunError::AppColumnsLost { file: item.name.clone(), columns });
            }
        }
        // The references of files follow a rename or a drop of their field in this same transaction. Each step is
        // checked against the tables that the SQL of the section left first: a step that does not fit fails it all.
        if !item.file_steps.is_empty() {
            let shape = read_shape(conn).map_err(RunError::StepShape)?;
            let refused = |file_step: &FileStep, reason| RunError::FileStep {
                package: item.package.clone(),
                file: item.name.clone(),
                step: file_step.line(),
                reason,
            };
            for file_step in &item.file_steps {
                file_step.check(&item.package, &shape).map_err(|reason| refused(file_step, reason))?;
            }
            for file_step in &item.file_steps {
                let count = file_step.run(conn, &shape, applied_at).map_err(|error| match error {
                    StepError::Refused(reason) => refused(file_step, reason),
                    StepError::Sql(source) => failed(source),
                })?;
                tracing::debug!(package = %item.package, name = %item.name, step = %file_step.line(), count, "file step");
            }
        }
        if let Some(held_before) = before.as_ref().filter(|_| held) {
            let after = snapshot(conn)?;
            let changed = changed_rows(held_before, &after);
            if let Some(error) = first_violation((&item.package, &item.name), run, &core, item.private_tables.as_ref(), &changed) {
                return Err(error);
            }
            audit_rows += delete_dropped_audit(conn, &item.package, &changed, &after).map_err(failed)?;
            before = Some(after);
        }
        if item.up {
            let guard = held.then(|| WriteGuard::install(&item.package, run, true));
            item.run_step(conn, steps, Direction::Up, guard.as_ref())?;
            drop(guard);
            let down_step = item.module_to_store(steps)?;
            conn.execute(
                "INSERT INTO _migrations (package, name, checksum, applied_at, down, down_step, data_step) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    item.package.as_str(),
                    item.name,
                    item.checksum,
                    applied_at,
                    item.down,
                    down_step,
                    item.data_step.is_some()
                ],
            )
            .map_err(step("record the migration in the ledger"))?;
        } else {
            conn.execute("DELETE FROM _migrations WHERE package = ?1 AND name = ?2", [item.package.as_str(), &item.name])
                .map_err(step("remove the migration from the ledger"))?;
        }
    }
    Ok(audit_rows)
}

/// Deletes the audit rows of each collection of `package` whose table the file dropped or renamed (plan Task 8b, ruling
/// 15): a later version that adds a collection with the same name would show the old rows under its new read rule. A
/// rename is a drop of the old name: the rows are deleted, not moved, as the runner cannot tell a rename from a drop and
/// an add. A rebuild keeps its table name, so it is no drop. `changed` and `after` are the snapshot diff and the snapshot
/// after the file. A database with no table `audit` (a bare test database or a build copy) has no audit row. Gives the
/// count of the deleted rows.
fn delete_dropped_audit(
    conn: &Connection,
    package: &PackageName,
    changed: &[(&SchemaRow, Change)],
    after: &Snapshot,
) -> rusqlite::Result<u64> {
    if !after.contains_key(&("table".to_string(), ferrobase_data::audit::AUDIT_COLLECTION.to_string())) {
        return Ok(0);
    }
    let mut count = 0;
    let dropped = changed.iter().filter(|(row, change)| *change == Change::Removed && row.kind == "table" && !row.temp);
    for collection in dropped.filter_map(|(row, _)| collection_of(package, &row.name)) {
        count += ferrobase_data::uninstall::delete_audit_rows_on(conn, &collection)?;
    }
    Ok(count)
}

/// The collection of `package` whose table is `table` (`<package>_<short>`, any letter case), or `None` for a table of
/// another form (a private `_` table, a search table).
fn collection_of(package: &PackageName, table: &str) -> Option<CollectionName> {
    let lower = plain_name(table);
    let short = lower.strip_prefix(package.as_str())?.strip_prefix('_')?;
    CollectionName::new(package, short).ok()
}

/// A data step writes rows with no `_seq` stamp, so no client can get them as a delta: the database id changes in the
/// same transaction, and each client then takes a new snapshot. A crash cannot leave the steps committed and the id old.
/// A connection with no `_meta` table is not a database of a server (a bare test database or a build copy): it has no
/// client, so it has no id to change. `ran_step` is true when a data step ran.
fn replace_id_after_steps(conn: &Connection, ran_step: bool) -> Result<(), RunError> {
    if !ran_step {
        return Ok(());
    }
    let has_meta = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_meta'", [], |_| Ok(()))
        .optional()
        .map_err(step("look for the _meta table"))?
        .is_some();
    if !has_meta {
        return Ok(());
    }
    let (old, new) = ferrobase_data::replace_database_id_in(conn).map_err(RunError::DatabaseId)?;
    tracing::info!(event = "database_id_replaced", old, new, "a data step ran: clients take new snapshots");
    Ok(())
}

/// A down step can lose data with no row change that the writer counts (SQLite calls no change hook for `DROP TABLE` or
/// `ALTER TABLE ... DROP COLUMN`), and its rows get no tombstone: no client can get the loss as a delta. So after the
/// downs the sequence number moves up by 1 and the horizon follows it (`ferrobase_data::raise_unstamped`), in the same
/// migration transaction, and each cursor from before the downs gets a full read. A connection with no `_meta` table is
/// skipped, as in [`replace_id_after_steps`] (a bare test database or a build copy has no client). A database that the
/// server opened always has `_horizons` too: a `_meta` with no `_horizons` is an error, and the migration rolls back
/// (fail closed: a down never commits without its raise). The delete of the audit rows of a dropped collection
/// ([`delete_dropped_audit`]) makes no change frame either, so it raises in the same way. `needed` is true when a down ran
/// or an audit row was deleted.
fn raise_after_unstamped(conn: &Connection, needed: bool) -> Result<(), RunError> {
    if !needed {
        return Ok(());
    }
    let has_meta = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_meta'", [], |_| Ok(()))
        .optional()
        .map_err(step("look for the _meta table"))?
        .is_some();
    if !has_meta {
        return Ok(());
    }
    let seq = ferrobase_data::raise_unstamped(conn).map_err(step("raise the number and the horizon after unstamped changes"))?;
    tracing::info!(event = "horizon_raised", seq, "a down ran or audit rows went: each cursor from before it reads in full");
    Ok(())
}

/// Applies every pending migration of `packages`, core first, then the packages in the order given, each
/// package's files in number order, in one transaction. Returns what it applied, in that order.
///
/// # Errors
///
/// Each refusal of the module documentation, before anything runs; a statement that fails (it names
/// the package and the file); a foreign-key violation; and a failure to turn foreign keys on again,
/// after which the connection must not be used. On every error but the last, nothing is changed.
pub fn up(conn: &mut Connection, packages: &[PackageMigrations]) -> Result<Vec<Applied>, RunError> {
    up_inner(conn, packages, None)
}

/// As [`up`], with a runner of data steps: the `up` of the data step of a migration runs right after its SQL, on the same
/// connection, in the same transaction. A failure of a step rolls everything back.
///
/// # Errors
///
/// Those of [`up`], and [`RunError::DataStep`].
pub fn up_with(conn: &mut Connection, packages: &[PackageMigrations], steps: &mut dyn DataStep) -> Result<Vec<Applied>, RunError> {
    up_inner(conn, packages, Some(steps))
}

/// `up` (no runner: a pending data step is refused) and `up_with`.
fn up_inner(conn: &mut Connection, packages: &[PackageMigrations], steps: Option<&mut dyn DataStep>) -> Result<Vec<Applied>, RunError> {
    let started = Instant::now();
    let span =
        tracing::info_span!("migrate_up", packages = packages.len(), pending = tracing::field::Empty, duration_ms = tracing::field::Empty);
    let _entered = span.enter();
    let ledger = read_ledger(conn)?;
    refuse_old_builtin(ledger.keys().map(String::as_str), builtin_of(packages))?;
    let mut work = Vec::new();
    for migrations in ordered(packages) {
        for checked in plan(migrations, &ledger)?.into_iter().filter(|checked| !checked.applied) {
            let parsed = parsed(&migrations.package, checked.file)?;
            let down = stored_down(&migrations.package, checked.file)?;
            work.push(Work {
                package: migrations.package.clone(),
                name: checked.file.name.clone(),
                checksum: file_checksum(checked.file),
                statements: parsed.up,
                file_steps: parsed.up_files,
                data_step: checked.file.data.as_ref().map(|_| checked.file.data_name()),
                down,
                private_tables: migrations.private_tables.clone(),
                up: true,
                stored_step: None,
            });
        }
    }
    span.record("pending", work.len());
    // The built-in files run alone in a scratch database: their tables hold the package files, and their columns of
    // `users` hold the app files and the built-in files that run after an app file.
    let core = if work.is_empty() { None } else { builtin_core(packages)? };
    refuse_app_work(&work, core.as_ref())?;
    let mut skipped = SkipDataSteps;
    let steps: &mut dyn DataStep = match steps {
        Some(steps) => steps,
        None => {
            if let Some(Work { package, data_step: Some(file), .. }) = work.iter().find(|item| item.data_step.is_some()) {
                return Err(RunError::NeedsDataStep { package: package.clone(), file: file.clone() });
            }
            &mut skipped
        }
    };
    if !work.is_empty() {
        // Every package that the caller gives, also one with nothing pending: its tables are in the database. The app owns
        // no table, so it is never an owner (`app_passwords` would be its table by name).
        let run: BTreeSet<PackageName> =
            packages.iter().map(|migrations| migrations.package.clone()).filter(|name| !name.is_builtin() && !name.is_app()).collect();
        run_files(conn, &work, core.as_ref(), &run, steps)?;
    }
    for item in &work {
        tracing::debug!(package = %item.package, name = %item.name, "migration applied");
    }
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    tracing::info!(applied = work.len(), "migrations applied");
    Ok(work.iter().map(Work::applied).collect())
}

/// Reverses the applied migrations of `package` that come after `to` (a file name, with or without
/// `.sql`), last first, in one transaction, and removes their ledger rows. `to: None` reverses all of
/// the package's migrations. Returns what it reversed, in that order.
///
/// Every file to reverse must have a `-- down` section; this is checked for all of them before any
/// runs. A table of another package may reference a table that a down step drops: when rows point
/// to it, `foreign_key_check` fails and nothing changes; when no row does, SQLite allows the dangling
/// `REFERENCES`, and the start-up shape check of the next `serve` reports what no longer matches.
///
/// # Errors
///
/// The refusals of [`up`], [`RunError::UnknownTarget`], [`RunError::NoDown`], a statement that fails,
/// a foreign-key violation, and a failure to turn foreign keys on again. On every error but the last,
/// nothing is changed.
pub fn down(conn: &mut Connection, package: &PackageMigrations, to: Option<&str>) -> Result<Vec<Applied>, RunError> {
    down_inner(conn, package, to, None, None)
}

/// As [`down`], with a runner of data steps: the `down` of the data step of a migration runs right before its SQL down
/// section. A migration whose step has no `down` stops the reversal, before anything runs.
///
/// # Errors
///
/// Those of [`down`], [`RunError::NoDataDown`] and [`RunError::DataStep`].
pub fn down_with(
    conn: &mut Connection,
    package: &PackageMigrations,
    to: Option<&str>,
    steps: &mut dyn DataStep,
) -> Result<Vec<Applied>, RunError> {
    down_inner(conn, package, to, Some(steps), None)
}

/// As [`down_with`] (`steps` is optional), and a down section is also held to core's tables: `core` is the built-in
/// package `ferrobase`, whose files make the tables that no package may change. A package file of `up` is held to the same rule.
///
/// # Errors
///
/// Those of [`down_with`], and [`RunError::CoreTableChanged`].
pub fn down_in(
    conn: &mut Connection,
    package: &PackageMigrations,
    to: Option<&str>,
    steps: Option<&mut dyn DataStep>,
    core: &PackageMigrations,
) -> Result<Vec<Applied>, RunError> {
    down_inner(conn, package, to, steps, Some(core))
}

fn down_inner(
    conn: &mut Connection,
    package: &PackageMigrations,
    to: Option<&str>,
    steps: Option<&mut dyn DataStep>,
    core: Option<&PackageMigrations>,
) -> Result<Vec<Applied>, RunError> {
    let span = tracing::info_span!("migrate_down", package = %package.package);
    let _entered = span.enter();
    let ledger = read_ledger(conn)?;
    refuse_old_builtin(ledger.keys().map(String::as_str), core)?;
    let files = plan(package, &ledger)?;
    let applied: Vec<&Checked<'_>> = files.iter().filter(|checked| checked.applied).collect();
    let keep = match to {
        None => 0,
        Some(target) => {
            let index = applied
                .iter()
                .position(|checked| checked.file.name == target || checked.file.name.strip_suffix(".sql") == Some(target))
                .ok_or_else(|| RunError::UnknownTarget { package: package.package.clone(), target: target.to_string() })?;
            index + 1
        }
    };
    let mut work = Vec::new();
    for checked in applied[keep..].iter().rev() {
        let parsed = parsed(&package.package, checked.file)?;
        let file_steps = parsed.down_files;
        let statements =
            parsed.down.ok_or_else(|| RunError::NoDown { package: package.package.clone(), file: checked.file.name.clone() })?;
        let data_step = checked.file.data.as_ref().map(|_| checked.file.data_name());
        if package.package.is_app() && data_step.is_some() {
            return Err(app_data_step_refused(&checked.file.name));
        }
        if let Some(file) = &data_step {
            let stem = checked.file.stem();
            match &steps {
                None => return Err(RunError::NeedsDataStep { package: package.package.clone(), file: file.clone() }),
                Some(runner) if !runner.has_down(&package.package, stem) => {
                    return Err(RunError::NoDataDown { package: package.package.clone(), file: file.clone() });
                }
                Some(_) => {}
            }
        }
        work.push(Work {
            package: package.package.clone(),
            name: checked.file.name.clone(),
            checksum: String::new(),
            statements,
            file_steps,
            data_step,
            down: None,
            private_tables: package.private_tables.clone(),
            up: false,
            stored_step: None,
        });
    }
    let core = match core {
        Some(core) if !work.is_empty() => builtin_core(std::slice::from_ref(core))?,
        _ => None,
    };
    refuse_app_work(&work, core.as_ref())?;
    let mut skipped = SkipDataSteps;
    let steps: &mut dyn DataStep = match steps {
        Some(steps) => steps,
        None => &mut skipped,
    };
    if !work.is_empty() {
        // The packages that can own a table are those with an applied migration, and the package itself. The app owns no
        // table (`PackageName::parse` refuses `app`, a reserved name).
        let run: BTreeSet<PackageName> = ledger
            .keys()
            .filter_map(|name| PackageName::parse(name).ok())
            .chain(std::iter::once(package.package.clone()))
            .filter(|name| !name.is_app())
            .collect();
        run_files(conn, &work, core.as_ref(), &run, steps)?;
    }
    tracing::info!(reversed = work.len(), "migrations reversed");
    Ok(work.iter().map(Work::applied).collect())
}

/// The applied files of one package to run down from the ledger, newest first. `sql_only`: no data step runs (an
/// uninstall). `private_tables`: the declared private tables for the owner check (for a Rust package whose
/// declaration is gone: the `_<package>_` names that [`leftover_objects`] finds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Down {
    /// The package.
    pub package: PackageName,
    /// The ledger names of the files to reverse, newest first, with or without `.sql`.
    pub names: Vec<String>,
    /// True when no data step runs.
    pub sql_only: bool,
    /// The declared private tables of the package.
    pub private_tables: Option<BTreeSet<String>>,
}

/// The work of one operation. `downs` in reverse dependency order (an uninstall is a [`Down`] of every applied file
/// with `sql_only`); `uninstall` the packages whose leftovers the runner checks after their downs; `ups` in dependency
/// order (core first).
pub struct OperationWork<'a> {
    /// The downs, run first.
    pub downs: Vec<Down>,
    /// The packages to uninstall.
    pub uninstall: Vec<PackageName>,
    /// The packages whose pending files run after the downs.
    pub ups: &'a [PackageMigrations],
    /// The ledger rows that the plan read: the runner reads the ledger again in the transaction and gives
    /// [`RunError::PlanStale`] on a difference.
    pub expected: Vec<LedgerEntry>,
}

/// What an operation ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRun {
    /// The files that ran down.
    pub downs: Vec<Applied>,
    /// The files that ran up.
    pub ups: Vec<Applied>,
}

/// In one migration transaction: the downs from the ledger, then `also_before_ups` (the uninstall clean-up), then the
/// ups, then `also_after_ups` (the `_packages` writes and the shape check), then the foreign-key check, then the commit.
///
/// # Errors
///
/// Those of [`up_with`] and [`down_with`]; [`RunError::PlanStale`], [`RunError::NoDown`], [`RunError::Irreversible`],
/// [`RunError::UninstallNeedsDown`], [`RunError::UninstallLeftObjects`] and [`RunError::Also`]. Each error rolls back.
pub fn run_operation(
    conn: &mut Connection,
    work: &OperationWork<'_>,
    steps: &mut dyn DataStep,
    core: &PackageMigrations,
    also_before_ups: &mut dyn FnMut(&Connection) -> Result<(), String>,
    also_after_ups: &mut dyn FnMut(&Connection) -> Result<(), String>,
) -> Result<OperationRun, RunError> {
    let span = tracing::info_span!("migrate_operation", downs = work.downs.len(), ups = work.ups.len());
    let _entered = span.enter();
    let mut expected = work.expected.clone();
    expected.sort_by(|a, b| (&a.package, &a.name).cmp(&(&b.package, &b.name)));
    // The files of the operation, for the error of the foreign-key check: it runs after the work, outside the closure.
    let mut files: Vec<Applied> = Vec::new();
    let result = in_migration_transaction(conn, &[], |conn| {
        conn.execute_batch(LEDGER).map_err(step("create the migration ledger"))?;
        // The plan was read before the hold of the writer: the ledger must be what the plan read, or the plan is void.
        let current = ledger(conn)?;
        refuse_old_builtin(current.iter().map(|row| row.package.as_str()), Some(core))?;
        if current != expected {
            return Err(RunError::PlanStale);
        }
        // Every refusal comes from `plan_operation`, before the first statement runs.
        let core = builtin_core(std::slice::from_ref(core))?;
        let planned = plan_operation(work, &current, core.as_ref())?;
        files = planned.downs.iter().chain(&planned.ups).map(Work::applied).collect();
        let down_audit_rows = run_items(conn, &planned.downs, core.as_ref(), &planned.run, steps)?;
        raise_after_unstamped(conn, !planned.downs.is_empty() || down_audit_rows > 0)?;
        for package in &work.uninstall {
            let names = leftover_objects(conn, package)?;
            if !names.is_empty() {
                return Err(RunError::UninstallLeftObjects { package: package.clone(), names });
            }
        }
        also_before_ups(conn).map_err(RunError::Also)?;
        let up_audit_rows = run_items(conn, &planned.ups, core.as_ref(), &planned.run, steps)?;
        raise_after_unstamped(conn, up_audit_rows > 0)?;
        replace_id_after_steps(conn, planned.downs.iter().chain(&planned.ups).any(|item| item.data_step.is_some()))?;
        also_after_ups(conn).map_err(RunError::Also)?;
        Ok(OperationRun { downs: planned.downs.iter().map(Work::applied).collect(), ups: planned.ups.iter().map(Work::applied).collect() })
    });
    let run = result.map_err(|error| match error {
        RunError::ForeignKeys { violations, total, .. } => RunError::ForeignKeys { violations, total, files },
        other => other,
    })?;
    tracing::info!(downs = run.downs.len(), ups = run.ups.len(), "operation applied");
    Ok(run)
}

/// The files of an operation, planned against the ledger before anything runs.
struct Planned {
    downs: Vec<Work>,
    ups: Vec<Work>,
    /// The packages that can own a table: those of the ledger, of the downs and of the ups.
    run: BTreeSet<PackageName>,
}

/// The row of `package` that `target` names (a ledger name, with or without `.sql`).
fn find_entry<'a>(current: &'a [LedgerEntry], package: &PackageName, target: &str) -> Option<&'a LedgerEntry> {
    current.iter().find(|row| row.package == package.as_str() && (row.name == target || row.name.strip_suffix(".sql") == Some(target)))
}

/// Reads the downs from the ledger rows and the ups against the ledger that is left after the downs, and checks each app
/// file against `core` (see [`refuse_app_work`]). Writes nothing.
fn plan_operation(work: &OperationWork<'_>, current: &[LedgerEntry], core: Option<&Core>) -> Result<Planned, RunError> {
    let mut resolved: Vec<(&Down, Vec<&LedgerEntry>)> = Vec::new();
    for down in &work.downs {
        let mut rows = Vec::new();
        for target in &down.names {
            let row = find_entry(current, &down.package, target)
                .ok_or_else(|| RunError::UnknownTarget { package: down.package.clone(), target: target.clone() })?;
            rows.push(row);
        }
        resolved.push((down, rows));
    }
    // An uninstall first: a package with a file that has no down text is refused before the down of any of its files.
    // It reads the whole ledger of the package, not only the rows that the caller listed.
    for package in &work.uninstall {
        let files = files_with_no_down(current, package);
        if !files.is_empty() {
            return Err(RunError::UninstallNeedsDown { package: package.clone(), files });
        }
    }
    // A row that no down covers would stay in the ledger, and a later install would skip its file.
    for package in &work.uninstall {
        let left: Vec<String> = current
            .iter()
            .filter(|row| row.package == package.as_str())
            .filter(|row| !resolved.iter().any(|(down, rows)| down.package == *package && rows.iter().any(|other| other.name == row.name)))
            .map(|row| row.name.clone())
            .collect();
        if !left.is_empty() {
            return Err(RunError::UninstallLeftObjects { package: package.clone(), names: left });
        }
    }
    let mut downs = Vec::new();
    for (down, rows) in &resolved {
        for row in rows {
            let package = down.package.clone();
            let section = row.down.as_deref().ok_or_else(|| RunError::NoDown { package: package.clone(), file: row.name.clone() })?;
            let (statements, file_steps) =
                parse_down(section).map_err(|source| RunError::Parse { package: package.clone(), file: row.name.clone(), source })?;
            if package.is_app() && row.data_step {
                return Err(app_data_step_refused(&row.name));
            }
            let runs_step = row.data_step && !down.sql_only;
            if runs_step && row.down_step.is_none() {
                return Err(RunError::Irreversible { package, name: row.name.clone() });
            }
            let stem = row.name.strip_suffix(".sql").unwrap_or(&row.name);
            downs.push(Work {
                package,
                name: row.name.clone(),
                checksum: String::new(),
                statements,
                file_steps,
                data_step: runs_step.then(|| format!("{stem}{DATA_STEP_SUFFIX}")),
                down: None,
                private_tables: down.private_tables.clone(),
                up: false,
                stored_step: row.down_step.clone().filter(|_| runs_step),
            });
        }
    }
    let mut remaining: BTreeMap<String, Vec<LedgerRow>> = BTreeMap::new();
    for row in current.iter().filter(|row| !downs.iter().any(|down| down.package.as_str() == row.package && down.name == row.name)) {
        remaining.entry(row.package.clone()).or_default().push(LedgerRow {
            name: row.name.clone(),
            checksum: row.checksum.clone(),
            applied_at: row.applied_at,
        });
    }
    let mut ups = Vec::new();
    for migrations in ordered(work.ups) {
        for checked in plan(migrations, &remaining)?.into_iter().filter(|checked| !checked.applied) {
            let parsed = parsed(&migrations.package, checked.file)?;
            ups.push(Work {
                package: migrations.package.clone(),
                name: checked.file.name.clone(),
                checksum: file_checksum(checked.file),
                statements: parsed.up,
                file_steps: parsed.up_files,
                data_step: checked.file.data.as_ref().map(|_| checked.file.data_name()),
                down: stored_down(&migrations.package, checked.file)?,
                private_tables: migrations.private_tables.clone(),
                up: true,
                stored_step: None,
            });
        }
    }
    let run: BTreeSet<PackageName> = current
        .iter()
        .filter_map(|row| PackageName::parse(&row.package).ok())
        .chain(work.ups.iter().map(|migrations| migrations.package.clone()))
        .chain(work.downs.iter().map(|down| down.package.clone()))
        .filter(|package| !package.is_builtin() && !package.is_app())
        .collect();
    refuse_app_work(&downs, core)?;
    refuse_app_work(&ups, core)?;
    Ok(Planned { downs, ups, run })
}

/// The applied files of `older`'s package after the prefix that `older` gives, newest first.
///
/// # Errors
///
/// [`RunError::BadName`] and [`RunError::DowngradeDiverged`].
pub fn downgrade_downs(applied: &[LedgerEntry], older: &PackageMigrations) -> Result<Vec<String>, RunError> {
    let package = &older.package;
    let mut files = Vec::new();
    for file in &older.files {
        let number = number_of(&file.name).ok_or_else(|| RunError::BadName { package: package.clone(), file: file.name.clone() })?;
        files.push((number, file));
    }
    files.sort_by(|a, b| (a.0, &a.1.name).cmp(&(b.0, &b.1.name)));
    let mut rows: Vec<&LedgerEntry> = applied.iter().filter(|row| row.package == package.as_str()).collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    for (index, row) in rows.iter().enumerate() {
        let Some((_, file)) = files.get(index) else {
            return Ok(rows[index..].iter().rev().map(|row| row.name.clone()).collect());
        };
        if file.name != row.name || file_checksum(file) != row.checksum {
            return Err(RunError::DowngradeDiverged { package: package.clone(), file: file.name.clone() });
        }
    }
    Ok(Vec::new())
}

/// A loss of a down section: a loss line, a `DROP TABLE` or an `ALTER TABLE … DROP COLUMN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loss {
    /// The table.
    pub table: String,
    /// The column, or `None` when the whole table is lost.
    pub column: Option<String>,
}

/// The losses of a stored down section, in text order. A generated down names an item twice (its loss line and its
/// `DROP`): each loss is reported once, at its first place.
///
/// # Errors
///
/// The [`FileError`] of a section that [`crate::parse_down`] refuses. The caller knows the package and the file, and
/// wraps it.
pub fn down_losses(section: &str) -> Result<Vec<Loss>, FileError> {
    let lines = down_loss_entries(section)?;
    // `down_loss_entries` tokenized the same text, so this does not fail; a failure is an error, never fewer losses.
    let tokens = lex::tokenize(section).map_err(|source| {
        let at = match source {
            lex::LexError::Unterminated { at, .. } | lex::LexError::Unexpected { at, .. } => at,
        };
        FileError::Lex { line: section.get(..at).map_or(1, |text| text.matches('\n').count() + 1), source }
    })?;
    let mut found: Vec<(usize, Loss)> = lines
        .into_iter()
        .map(|(at, entry)| {
            let loss = match entry.split_once('.') {
                Some((table, column)) => Loss { table: table.to_string(), column: Some(column.to_string()) },
                None => Loss { table: entry, column: None },
            };
            (at, loss)
        })
        .collect();
    for (index, token) in tokens.iter().enumerate() {
        if let Some(loss) = dropped_by(&tokens[index..]) {
            found.push((token.start, loss));
        }
    }
    // Stable: a loss line and the drop that follows it keep the order of the text.
    found.sort_by_key(|(at, _)| *at);
    let mut losses: Vec<Loss> = Vec::new();
    for (_, loss) in found {
        if !losses.contains(&loss) {
            losses.push(loss);
        }
    }
    Ok(losses)
}

/// The loss of the statement that starts at `tokens[0]`: `DROP TABLE [IF EXISTS] <table>` or
/// `ALTER TABLE <table> DROP [COLUMN] <column>`.
fn dropped_by(tokens: &[lex::Token<'_>]) -> Option<Loss> {
    // The name at `at`, with the schema in front of it left out.
    let table_at = |at: usize| match tokens.get(at + 1) {
        Some(dot) if dot.kind == lex::TokenKind::Dot => tokens.get(at + 2).and_then(lex::Token::name).map(|table| (table, at + 3)),
        _ => tokens.get(at).and_then(lex::Token::name).map(|table| (table, at + 1)),
    };
    let first = tokens.first()?;
    let second = tokens.get(1)?;
    if first.is_word("DROP") && second.is_word("TABLE") {
        let at = if tokens.get(2).is_some_and(|word| word.is_word("IF")) && tokens.get(3).is_some_and(|word| word.is_word("EXISTS")) {
            4
        } else {
            2
        };
        return table_at(at).map(|(table, _)| Loss { table, column: None });
    }
    if first.is_word("ALTER") && second.is_word("TABLE") {
        let (table, next) = table_at(2)?;
        if !tokens.get(next)?.is_word("DROP") {
            return None;
        }
        let at = if tokens.get(next + 1).is_some_and(|word| word.is_word("COLUMN")) { next + 2 } else { next + 1 };
        let column = tokens.get(at)?.name()?;
        return Some(Loss { table, column: Some(column) });
    }
    None
}

/// The names of `sqlite_schema` that `package` owns (`<package>_…`, `_<package>_…`).
///
/// # Errors
///
/// [`RunError::Step`].
pub fn leftover_objects(conn: &Connection, package: &PackageName) -> Result<Vec<String>, RunError> {
    // Two ranges of the lower-case names, `<package>_…` and `_<package>_…`: '`' is the character after '_'. No SQL text
    // is built from the name; the range ends are bound.
    let word = package.as_str();
    let bounds = [format!("{word}_"), format!("{word}`"), format!("_{word}_"), format!("_{word}`")];
    let names: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_schema WHERE (lower(name) >= ?1 AND lower(name) < ?2) OR (lower(name) >= ?3 AND lower(name) < ?4) ORDER BY name",
        )
        .and_then(|mut statement| statement.query_map(rusqlite::params![bounds[0], bounds[1], bounds[2], bounds[3]], |r| r.get(0))?.collect())
        .map_err(step("read the objects of the package"))?;
    // A name that has no `_` after the package word, or whose word is another package's, is not the package's.
    let owners = BTreeSet::from([package.clone()]);
    Ok(names.into_iter().filter(|name| ferrobase_data::table_owner(name, &owners).is_some()).collect())
}

/// The applied files of `package` whose stored `down` is `NULL`, in name order.
#[must_use]
pub fn files_with_no_down(applied: &[LedgerEntry], package: &PackageName) -> Vec<String> {
    let mut names: Vec<String> =
        applied.iter().filter(|row| row.package == package.as_str() && row.down.is_none()).map(|row| row.name.clone()).collect();
    names.sort();
    names
}

/// The applied and pending migrations of each package, core first, then in the order given. A pure read: it creates no ledger.
///
/// # Errors
///
/// A file with a bad name, and a ledger that cannot be read.
pub fn status(conn: &Connection, packages: &[PackageMigrations]) -> Result<Vec<PackageStatus>, RunError> {
    let ledger = read_ledger(conn)?;
    refuse_old_builtin(ledger.keys().map(String::as_str), builtin_of(packages))?;
    let mut out = Vec::new();
    for migrations in ordered(packages) {
        let mut files: Vec<(u32, &MigrationFile)> = Vec::new();
        for file in &migrations.files {
            let number =
                number_of(&file.name).ok_or_else(|| RunError::BadName { package: migrations.package.clone(), file: file.name.clone() })?;
            files.push((number, file));
        }
        files.sort_by(|a, b| (a.0, &a.1.name).cmp(&(b.0, &b.1.name)));
        let rows = ledger.get(migrations.package.as_str()).map_or_default(Vec::as_slice);
        let mut applied: Vec<(Option<u32>, AppliedStatus)> = rows
            .iter()
            .map(|row| {
                let file = files.iter().find(|(_, file)| file.name == row.name);
                let checksum_ok = file.is_some_and(|(_, file)| file_checksum(file) == row.checksum);
                (number_of(&row.name), AppliedStatus { name: row.name.clone(), applied_at: row.applied_at, checksum_ok })
            })
            .collect();
        applied.sort_by(|a, b| (a.0, &a.1.name).cmp(&(b.0, &b.1.name)));
        let names: BTreeSet<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        out.push(PackageStatus {
            package: migrations.package.clone(),
            applied: applied.into_iter().map(|(_, status)| status).collect(),
            pending: files.iter().filter(|(_, file)| !names.contains(file.name.as_str())).map(|(_, file)| file.name.clone()).collect(),
        });
    }
    Ok(out)
}

/// Runs `statements` in one transaction with the foreign-key procedure of the module documentation.
/// It is what [`up`] and [`down`] use, with no ledger.
///
/// # Errors
///
/// [`RunError::Statement`] with the number of the statement that failed, [`RunError::ForeignKeys`],
/// [`RunError::TransactionOpen`], and the pragma errors. On every error but
/// [`RunError::ConnectionUnusable`], nothing is changed.
pub fn run_statements(conn: &Connection, statements: &[String]) -> Result<(), RunError> {
    in_migration_transaction(conn, &[], |conn| {
        for (index, statement) in statements.iter().enumerate() {
            conn.execute_batch(statement).map_err(|source| RunError::Statement { number: index + 1, source })?;
        }
        Ok(())
    })
}

fn foreign_keys(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))
}

/// Ends a transaction that is still open and turns foreign keys on; `Err` with the value read back
/// when they are not on.
fn restore(conn: &Connection) -> Result<(), Option<i64>> {
    if !conn.is_autocommit()
        && let Err(error) = conn.execute_batch("ROLLBACK")
    {
        tracing::error!(error = %error, "the migration transaction did not roll back");
    }
    if let Err(error) = conn.execute_batch("PRAGMA foreign_keys = ON") {
        tracing::error!(error = %error, "foreign keys cannot be turned on again");
        return Err(None);
    }
    match foreign_keys(conn) {
        Ok(1) => Ok(()),
        Ok(found) => Err(Some(found)),
        Err(_) => Err(None),
    }
}

/// Restores the connection when the work panics.
struct Restore<'c> {
    conn: &'c Connection,
    armed: bool,
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if self.armed && restore(self.conn).is_err() {
            tracing::error!("foreign keys did not turn on again after a panic in a migration; the connection must not be used");
        }
    }
}

/// The foreign-key procedure: (a) no open transaction; (b) foreign keys off; (c) read back as off;
/// then the pragmas of `ferrobase_data::search::WRITER_PRAGMAS`; (d) `BEGIN IMMEDIATE`; (e) the work;
/// (f) `foreign_key_check`; (g) `COMMIT`; (h) on every path out, a rollback if the transaction is still open, and foreign keys on, read back. `files` are the
/// migration files that `work` runs, for the error of (f).
fn in_migration_transaction<T>(
    conn: &Connection,
    files: &[Applied],
    work: impl FnOnce(&Connection) -> Result<T, RunError>,
) -> Result<T, RunError> {
    if !conn.is_autocommit() {
        return Err(RunError::TransactionOpen);
    }
    let mut guard = Restore { conn, armed: true };
    let result = (|| {
        conn.execute_batch("PRAGMA foreign_keys = OFF").map_err(step("turn foreign keys off"))?;
        let found = foreign_keys(conn).map_err(step("read PRAGMA foreign_keys"))?;
        if found != 0 {
            return Err(RunError::ForeignKeysNotOff { found });
        }
        conn.execute_batch(ferrobase_data::search::WRITER_PRAGMAS).map_err(step("turn recursive triggers on"))?;
        conn.execute_batch("BEGIN IMMEDIATE").map_err(step("begin the migration transaction"))?;
        let out = work(conn)?;
        check_foreign_keys(conn, files)?;
        conn.execute_batch("COMMIT").map_err(step("commit the migration transaction"))?;
        Ok(out)
    })();
    guard.armed = false;
    match restore(conn) {
        Ok(()) => result,
        Err(found) => Err(RunError::ConnectionUnusable { found, earlier: result.err().map(Box::new) }),
    }
}

fn check_foreign_keys(conn: &Connection, files: &[Applied]) -> Result<(), RunError> {
    let rows: Vec<Violation> = conn
        .prepare("SELECT \"table\", rowid, parent FROM pragma_foreign_key_check")
        .and_then(|mut statement| {
            statement.query_map([], |r| Ok(Violation { table: r.get(0)?, rowid: r.get(1)?, parent: r.get(2)? }))?.collect()
        })
        .map_err(step("run PRAGMA foreign_key_check"))?;
    if rows.is_empty() {
        return Ok(());
    }
    let total = rows.len();
    Err(RunError::ForeignKeys { violations: rows.into_iter().take(MAX_VIOLATIONS).collect(), total, files: files.to_vec() })
}

/// One difference of [`check_shape`], with the package of its table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    /// The package of the table: of the collection with that table name, else of the text before the
    /// table name's first `_`, else core. `None` when that text names no installed package.
    pub package: Option<PackageName>,
    /// The difference.
    pub difference: Difference,
}

/// The differences between the tables of a database and a schema; `Display` gives one line for the
/// summary and one line for each difference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeMismatch {
    /// The differences, in the order of [`compare`].
    pub differences: Vec<Mismatch>,
}

impl ShapeMismatch {
    /// The packages that have a difference: the built-in package first, then the app, then the packages by name. A
    /// table of no installed package adds none.
    #[must_use]
    pub fn packages(&self) -> Vec<&PackageName> {
        let rank = |package: &PackageName| match (package.is_builtin(), package.is_app()) {
            (true, _) => 0,
            (false, true) => 1,
            (false, false) => 2,
        };
        let set: BTreeSet<(u8, &PackageName)> =
            self.differences.iter().filter_map(|m| m.package.as_ref()).map(|package| (rank(package), package)).collect();
        set.into_iter().map(|(_, package)| package).collect()
    }
}

impl fmt::Display for ShapeMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the tables of the database do not match the schema:")?;
        for mismatch in &self.differences {
            write!(f, "\n  {}", mismatch.difference)?;
            if let (None, Difference::TableExtra { table }) = (&mismatch.package, &mismatch.difference)
                && let Some((prefix, _)) = table.split_once('_')
            {
                write!(f, " (no package `{prefix}` is installed)")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for ShapeMismatch {}

/// Why [`check_shape`] failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ShapeCheckError {
    /// The tables differ from the schema.
    #[error(transparent)]
    Mismatch(ShapeMismatch),
    /// The shape of the database cannot be read.
    #[error("cannot read the tables of the database")]
    Read(#[source] ShapeError),
    /// The wanted shape of the schema cannot be made.
    #[error("cannot make the tables that the schema wants")]
    Wanted(#[source] ShapeError),
}

/// The table that a difference is about.
fn table_of(difference: &Difference) -> &str {
    match difference {
        Difference::TableMissing { table }
        | Difference::TableExtra { table }
        | Difference::Strict { table, .. }
        | Difference::WithoutRowid { table, .. }
        | Difference::ColumnMissing { table, .. }
        | Difference::ColumnExtra { table, .. }
        | Difference::ColumnChanged { table, .. }
        | Difference::CheckMissing { table, .. }
        | Difference::CheckExtra { table, .. }
        | Difference::IndexMissing { table, .. }
        | Difference::IndexExtra { table, .. }
        | Difference::SearchMissing { table, .. }
        | Difference::SearchExtra { table, .. }
        | Difference::SearchChanged { table, .. } => table,
        Difference::ObjectExtra { object } | Difference::ObjectMissing { object } => &object.table,
    }
}

/// The package of a difference (see [`Mismatch::package`]): the app for a column of `users` that is no built-in field
/// (an extra field of `users.ts`, or a column that the schema does not declare: every built-in column is declared),
/// else the package of its table.
fn package_of(schema: &Schema, difference: &Difference) -> Option<PackageName> {
    let app_column = match difference {
        Difference::ColumnMissing { table, column } | Difference::ColumnChanged { table, column, .. } => {
            table == USERS_TABLE && schema.app_user_fields().contains(column)
        }
        Difference::ColumnExtra { table, .. } => table == USERS_TABLE,
        _ => false,
    };
    if app_column {
        return Some(PackageName::app());
    }
    package_of_table(schema, table_of(difference))
}

/// The package of a table name (see [`Mismatch::package`]).
fn package_of_table(schema: &Schema, table: &str) -> Option<PackageName> {
    if let Some(name) = schema.collections.keys().find(|name| name.table() == table) {
        return Some(name.package().cloned().unwrap_or_else(PackageName::builtin));
    }
    match table.split_once('_') {
        None => Some(PackageName::builtin()),
        Some((prefix, _)) => {
            schema.collections.keys().filter_map(|name| name.package()).find(|package| package.as_str() == prefix).cloned()
        }
    }
}

/// Compares the tables of the database, of core and of every package, with the tables that `schema`
/// wants, by the comparison of the generator. A table that no collection declares is a difference: a
/// table of a package that was removed from the app is one.
///
/// # Errors
///
/// [`ShapeCheckError::Mismatch`] with every difference, or a shape that cannot be read or made.
///
/// `skip_objects` names the core's private triggers (part 1c, ruling R-g: the auth crate makes them at each start, and
/// no schema declares them). A trigger is skipped when its name is in the list and its table is the table of a core
/// collection; the same name on a package's table is still a difference, so a package cannot use the list.
///
/// `private_tables` holds the declared private tables of the Rust packages: each trigger on one of them is skipped,
/// because the package's migration made it and no schema declares it.
pub fn check_shape(
    conn: &Connection,
    schema: &Schema,
    skip_objects: &[&str],
    private_tables: &BTreeSet<String>,
) -> Result<(), ShapeCheckError> {
    let mut current = read_shape(conn).map_err(ShapeCheckError::Read)?;
    let core_tables: BTreeSet<String> =
        schema.collections.keys().filter(|name| name.package().is_none_or(PackageName::is_builtin)).map(CollectionName::table).collect();
    current.objects.retain(|object| {
        let core_private = skip_objects.contains(&object.name.as_str()) && core_tables.contains(&object.table);
        let package_private = private_tables.contains(&object.table.to_ascii_lowercase());
        !(object.kind == ObjectKind::Trigger && (core_private || package_private))
    });
    let wanted = wanted_shape(schema).map_err(ShapeCheckError::Wanted)?;
    let differences = compare(&current, &wanted);
    if differences.is_empty() {
        return Ok(());
    }
    let differences = differences.into_iter().map(|difference| Mismatch { package: package_of(schema, &difference), difference }).collect();
    Err(ShapeCheckError::Mismatch(ShapeMismatch { differences }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_in_the_work_ends_the_transaction_and_turns_foreign_keys_on() {
        let conn = ferrobase_data::connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON; CREATE TABLE t (x);").unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<(), RunError> = in_migration_transaction(&conn, &[], |conn| {
                conn.execute_batch("INSERT INTO t VALUES (1)").unwrap();
                panic!("boom");
            });
        }));
        assert!(outcome.is_err());
        assert!(conn.is_autocommit());
        assert_eq!(foreign_keys(&conn).unwrap(), 1);
        let rows: i64 = conn.query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0, "rolled back");
    }

    fn schema_row(kind: &str, name: &str, table: &str, temp: bool) -> SchemaRow {
        SchemaRow { kind: kind.to_string(), name: name.to_string(), table: table.to_string(), sql: Some(String::new()), temp }
    }

    /// The second layer of ruling 7: after its statements, an app file may only have changed the table row of `users`.
    /// The statement check stops every such SQL first, so this calls `first_violation` with made-up changes.
    #[test]
    fn an_app_file_may_only_change_the_table_row_of_users() {
        let app = PackageName::app();
        let check = |row: &SchemaRow, change: Change| {
            first_violation((&app, "0001_x.sql"), &BTreeSet::new(), &BTreeSet::from(["users".to_string()]), None, &[(row, change)])
        };
        let refused = [
            (schema_row("index", "ix_users:nickname", "users", false), Change::Added),
            (schema_row("table", "users", "users", false), Change::Removed),
            (schema_row("table", "users", "users", false), Change::Added),
            (schema_row("table", "users", "users", true), Change::Changed),
            (schema_row("view", "users", "users", false), Change::Changed),
            (schema_row("trigger", "users", "users", false), Change::Changed),
            (schema_row("table", "u2", "u2", false), Change::Added),
        ];
        for (row, change) in &refused {
            let error = check(row, *change);
            assert!(matches!(error, Some(RunError::AppFileRefused { .. })), "{row:?} {change:?}: {error:?}");
        }
        let users = schema_row("table", "Users", "Users", false);
        assert!(check(&users, Change::Changed).is_none());
    }

    /// Ruling 16: the built-in package first, then the app, then the packages by name (`ab` sorts before `app`).
    #[test]
    fn the_packages_of_a_mismatch_are_builtin_then_app_then_the_packages() {
        let mismatch =
            |package: PackageName| Mismatch { package: Some(package), difference: Difference::TableMissing { table: "t".into() } };
        let parse = |name: &str| PackageName::parse(name).unwrap();
        let shape = ShapeMismatch {
            differences: vec![
                mismatch(parse("crm")),
                mismatch(PackageName::app()),
                mismatch(parse("ab")),
                mismatch(PackageName::builtin()),
            ],
        };
        let names: Vec<&str> = shape.packages().into_iter().map(PackageName::as_str).collect();
        assert_eq!(names, ["ferrobase", "app", "ab", "crm"]);
    }

    /// A message names the file of the app by its path below the app directory, `migrations/<file>`.
    #[test]
    fn a_message_names_the_app_file_by_its_path() {
        let error = |package: PackageName| RunError::CoreTableChanged { package, file: "0001_x.sql".into(), table: "users".into() };
        assert!(
            error(PackageName::app()).to_string().contains("the migration migrations/0001_x.sql changes"),
            "{}",
            error(PackageName::app())
        );
        let notes = error(PackageName::parse("notes").unwrap());
        assert!(notes.to_string().contains("the migration packages/notes/migrations/0001_x.sql changes"), "{notes}");
    }

    #[test]
    fn a_file_name_is_four_digits_an_underscore_and_a_name() {
        assert_eq!(number_of("0001_init.sql"), Some(1));
        assert_eq!(number_of("0042_a_b9.sql"), Some(42));
        for bad in ["001_x.sql", "0001x.sql", "0001_.sql", "0001_X.sql", "0001_x.sq", "０001_x.sql", "0001_x-y.sql"] {
            assert_eq!(number_of(bad), None, "{bad}");
        }
    }
}
