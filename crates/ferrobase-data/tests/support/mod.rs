//! Test support: tables for a schema, in the form of the canonical DDL of the migration generator.
//!
//! The DDL is the production DDL (`ferrobase_migrate::create_statements`), so a test never writes DDL
//! text itself. `ferrobase-migrate` is a dev-dependency of `ferrobase-data`: a dev-dependency cycle is
//! allowed, and the integration tests link the one build of `ferrobase-data`.
use ferrobase_data::Schema;

/// The canonical statements for every collection of the schema, in the order of the collections.
pub fn statements(schema: &Schema) -> Vec<String> {
    let mut all = Vec::new();
    for name in schema.collections.keys() {
        all.extend(ferrobase_migrate::create_statements(schema, &name.table()).expect("canonical DDL"));
    }
    all
}

/// The statements of [`statements`], joined by a newline, for `execute_batch`.
pub fn ddl(schema: &Schema) -> String {
    statements(schema).join("\n")
}
