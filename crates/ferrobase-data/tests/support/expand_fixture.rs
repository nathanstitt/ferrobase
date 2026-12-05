//! The schema and the table helpers of the expand tests (`expand_query.rs`, `expand_differential.rs`).
//!
//! Package `notes`:
//! - `teams` is dependent: a user reads a team when a `members` row names the team and the user.
//! - `members`: a user reads the own rows.
//! - `authors`, `notes` and `comments`: a user reads a row that is not private, and the own rows. Each
//!   has `secret`, a field that only the row's owner reads.
//! - `authors.team` points to `teams`; `notes.author` to `authors`; `notes.parent` to `notes` (a tree);
//!   `comments.note` to `notes` and `comments.author` to `authors`. `notes.secret_author` points to
//!   `authors` and has a read rule, so no expand may go through it.
//! - Each field that a back-relation reads has an index: `members.team`, `authors.team`, `notes.author`,
//!   `notes.parent`, `comments.note`.
use std::path::Path;

use ferrobase_data::{CollectionName, Database, ExpandLimits, Options, PackageName, Scalar, Schema, User, test_id};

const SCHEMA: &str = r#"{
    "formatVersion": 3,
    "collections": {
        "teams": {
            "fields": { "name": { "type": "text", "required": false } },
            "indexes": [],
            "rules": {
                "read": { "_exists": { "_collection": "members", "_on": { "team": { "_field": "id" }, "user": { "_user": "id" } } } },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "members": {
            "fields": {
                "team": { "type": "relation", "target": "teams", "onDelete": "cascade", "required": true },
                "user": { "type": "text", "required": true }
            },
            "indexes": [{ "fields": ["team"], "unique": false }],
            "rules": { "read": { "user": { "_eq": { "_user": "id" } } }, "create": {}, "update": {}, "delete": {} }
        },
        "authors": {
            "fields": {
                "name": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "team": { "type": "relation", "target": "teams", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["team"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "parent": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false },
                "secret_author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false,
                                   "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [{ "fields": ["author"], "unique": false }, { "fields": ["parent"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "comments": {
            "fields": {
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "body": { "type": "text", "required": false },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

/// The indexes that the schema declares, in the form of the migration generator.
const INDEXES: &str = r#"
    CREATE INDEX "ix_notes_members:team" ON "notes_members" ("team");
    CREATE INDEX "ix_notes_authors:team" ON "notes_authors" ("team");
    CREATE INDEX "ix_notes_notes:author" ON "notes_notes" ("author");
    CREATE INDEX "ix_notes_notes:parent" ON "notes_notes" ("parent");
    CREATE INDEX "ix_notes_comments:note" ON "notes_comments" ("note");
"#;

pub fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap();
    schema.validate().unwrap();
    schema
}

pub fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("notes/{short}")).unwrap()
}

/// The user of a short name: its id is `test_id` of the name.
pub fn user(name: &str) -> User {
    User { id: test_id(name).as_str().into(), role: "member".into() }
}

/// The id of a short name (`test_id`) as text, or null for `None`.
pub fn id(name: Option<&str>) -> Scalar {
    name.map_or(Scalar::Null, |name| Scalar::Text(test_id(name)))
}

/// The name that `test_id` made `id` of: the bytes of the hex digits after the first `0`, up to the padding.
pub fn name_of(id: &str) -> String {
    let bytes: Vec<u8> =
        (1..id.len() - 1).step_by(2).map(|at| u8::from_str_radix(&id[at..at + 2], 16).unwrap()).take_while(|byte| *byte != 0).collect();
    String::from_utf8(bytes).unwrap()
}

/// A database in `dir` with the tables and the indexes of the schema.
pub fn open(dir: &Path) -> Database {
    let db = Database::open(&dir.join("data"), schema(), Options::default()).unwrap();
    let ddl = format!("{}{INDEXES}", super::support::ddl(&schema()));
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    db
}

/// Text, or null for `None`.
pub fn text(value: Option<&str>) -> Scalar {
    value.map_or(Scalar::Null, |value| Scalar::Text(value.into()))
}

/// Inserts rows into the table of `short` with raw SQL on the writer (no commit, no seq), in one
/// transaction. Each row is its cells by column name; every row of one call has the same columns.
pub fn put(db: &Database, short: &str, rows: Vec<Vec<(&'static str, Scalar)>>) {
    let Some(first) = rows.first() else {
        return;
    };
    let columns: Vec<String> = first.iter().map(|(column, _)| format!("\"{column}\"")).collect();
    let marks = vec!["?"; columns.len()].join(", ");
    let text = format!("INSERT INTO \"{}\" ({}) VALUES ({marks})", name(short).table(), columns.join(", "));
    db.with_writer(move |conn| {
        let tx = conn.transaction().unwrap();
        {
            let mut insert = tx.prepare(&text).unwrap();
            for row in &rows {
                insert.execute(rusqlite::params_from_iter(row.iter().map(|(_, value)| value))).unwrap();
            }
        }
        tx.commit().unwrap();
    })
    .unwrap();
}

/// The bounds of the spec with at most `cap` children of one parent in a back node.
pub fn capped_at(cap: usize) -> ExpandLimits {
    ExpandLimits { back_relation_rows: cap, ..ExpandLimits::default() }
}
