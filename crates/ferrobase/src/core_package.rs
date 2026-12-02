//! The core package: the collections that every app has (`users` in this version) and their
//! migrations, compiled into the binary.
//!
//! The binary needs core's compiled schema with no JavaScript runtime at build time, so
//! `core/schema.compiled.json` is checked in beside `core/schema.ts`. A test evaluates `schema.ts`
//! and asserts that it equals the checked-in file. The core migrations are checked in and checked
//! against the generator step by step: each file after the first is what the generator writes from the
//! shape that the files before it make. A released file is history and is never written again.
use ferrobase_data::{PackageName, Schema, SchemaError};
use ferrobase_migrate::{MigrationFile, PackageMigrations};

/// The compiled core schema, as `core/schema.ts` gives it.
pub const COMPILED_SCHEMA: &str = include_str!("../core/schema.compiled.json");

/// The core migration files, by file name.
pub const MIGRATIONS: [(&str, &str); 3] = [
    ("0001_users.sql", include_str!("../core/migrations/0001_users.sql")),
    ("0002_role.sql", include_str!("../core/migrations/0002_role.sql")),
    ("0003_seq.sql", include_str!("../core/migrations/0003_seq.sql")),
];

/// The core schema.
///
/// # Errors
///
/// A compiled schema that is not valid; a test keeps the embedded one valid.
pub fn schema() -> Result<Schema, SchemaError> {
    Schema::from_compiled(&PackageName::core(), COMPILED_SCHEMA)
}

/// The core migrations, for the runner.
#[must_use]
pub fn migrations() -> PackageMigrations {
    PackageMigrations {
        package: PackageName::core(),
        files: MIGRATIONS.iter().map(|(name, text)| MigrationFile::new(*name, *text)).collect(),
    }
}
