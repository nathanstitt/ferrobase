//! The schema and the database of the search tests (`search_index.rs`; the query tests of part 1d).
//!
//! Package `demo`: `notes` (title, body, state: text; owner: relation to `users`, `setNull`; project:
//! relation to `projects`, `cascade`) with a search index on `title` and `body`, and `projects` (name).
//! Core: `users`. Every write rule allows every user.
use ferrobase_data::{Analyzer, Database, Options, PackageName, Schema, SearchIndex, engine};

const ALLOW: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The schema of the tests, with a search index of `analyzer` on `demo/notes` (`title`, `body`).
pub fn notes_schema(analyzer: Analyzer) -> Schema {
    let core = format!(r#"{{"formatVersion": 7, "collections": {{ "users": {{ "fields": {{}}, "indexes": [], {ALLOW} }} }} }}"#);
    let app = format!(
        r#"{{"formatVersion": 7, "collections": {{
            "projects": {{ "fields": {{ "name": {{ "type": "text", "required": false }} }}, "indexes": [], {ALLOW} }},
            "notes": {{
                "fields": {{
                    "title": {{ "type": "text", "required": true }},
                    "body": {{ "type": "text", "required": false }},
                    "state": {{ "type": "text", "required": false }},
                    "owner": {{ "type": "relation", "target": "users", "onDelete": "setNull", "required": false }},
                    "project": {{ "type": "relation", "target": "projects", "onDelete": "cascade", "required": false }}
                }},
                "indexes": [],
                {ALLOW}
            }}
        }} }}"#
    );
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).expect("core schema");
    let mut own = Schema::from_compiled(&PackageName::parse("demo").expect("package"), &app).expect("app schema");
    let notes = own.collections.iter_mut().find(|(name, _)| name.table() == "demo_notes").expect("notes").1;
    notes.search = Some(SearchIndex { fields: vec!["title".into(), "body".into()], analyzer, prefix_index: analyzer != Analyzer::Trigram });
    schema.merge(own).expect("merge");
    schema.validate().expect("valid");
    schema
}

/// A database in a temporary directory with the tables of `schema` (the `_doc` layout and the search
/// objects for a collection with `search`), made on the writer connection as the migration runner does.
pub fn search_db(schema: Schema, options: Options) -> (tempfile::TempDir, Database) {
    let dir = ferrobase_testlog::private_tempdir();
    let sql = super::support::ddl(&schema);
    let db = Database::open(&dir.path().join("data"), schema, options).expect("open");
    db.with_writer(move |conn| conn.execute_batch(&sql)).expect("writer").expect("tables");
    (dir, db)
}

/// True when the integrity check of the index of `table` passes.
pub fn integrity(database: &Database, table: &str) -> bool {
    let check = engine().names(table).check;
    database.with_writer(move |conn| conn.execute_batch(&check).is_ok()).unwrap_or(false)
}
