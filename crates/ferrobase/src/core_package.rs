//! The core package: the collections that every app has (`users` in this version) and their
//! migrations, compiled into the binary.
//!
//! The binary needs core's compiled schema with no JavaScript runtime at build time, so
//! `core/schema.compiled.json` is checked in beside `core/schema.ts`. A test evaluates `schema.ts`
//! and asserts that it equals the checked-in file; `core/migrations/0001_users.sql` is checked in the
//! same way against the generator.
use ferrobase_data::{PackageName, Schema, SchemaError};
use ferrobase_migrate::{MigrationFile, PackageMigrations};

/// The compiled core schema, as `core/schema.ts` gives it.
pub const COMPILED_SCHEMA: &str = include_str!("../core/schema.compiled.json");

/// The core migration files, by file name.
pub const MIGRATIONS: [(&str, &str); 1] = [("0001_users.sql", include_str!("../core/migrations/0001_users.sql"))];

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
