//! A database with a core `users` table, an app `notes` table that cascades from it, two private tables and the
//! guard of part 1c (spec 5.5) in a small form: the tests of `system_write` and of the auth scope use it.
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use ferrobase_data::{AuthGuard, CollectionName, Commit, Database, Op, Options, PackageName, Row, Schema, UserChange, Value, test_id};

/// The private tables of the fixture, the guarded columns of `users`, the changes table and the triggers.
pub const GUARD: AuthGuard = AuthGuard {
    private_tables: &["_secrets", "_changes", "_marks"],
    users_columns: &["superuser", "disabled", "email"],
    changes_table: "_changes",
    trigger_insert_tables: &[],
    marks_table: "_marks",
    triggers: &["users_change_role", "users_insert_guard"],
    trigger_tables: &[],
    trigger_columns: &[],
};

const CORE: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": {
                "name": { "type": "text", "required": true, "default": "" },
                "role": { "type": "text", "required": true, "default": "member" },
                "email": { "type": "text", "required": false },
                "disabled": { "type": "bool", "required": true, "default": false },
                "superuser": { "type": "bool", "required": true, "default": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": null, "update": null, "delete": null }
        }
    }
}"#;

const APP: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "relation", "target": "users", "onDelete": "cascade", "required": true }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The private tables and the two triggers, as the auth crate's `install` makes its own.
const PRIVATE_DDL: &str = r#"
    CREATE TABLE "_secrets" ("user" TEXT NOT NULL, "value" TEXT NOT NULL) STRICT;
    CREATE TABLE "_changes" ("n" INTEGER PRIMARY KEY AUTOINCREMENT, "user" TEXT NOT NULL, "kind" TEXT NOT NULL) STRICT;
    CREATE TABLE "_marks" ("seq" INTEGER PRIMARY KEY NOT NULL, "session" TEXT NOT NULL, "actor" TEXT NOT NULL,
        "user" TEXT NOT NULL, "at" INTEGER NOT NULL) STRICT;
    CREATE TRIGGER "users_change_role" AFTER UPDATE OF "role" ON "users" WHEN OLD."role" IS NOT NEW."role"
    BEGIN INSERT INTO "_changes" ("user", "kind") VALUES (OLD."id", 'role'); END;
    CREATE TRIGGER "users_insert_guard" BEFORE INSERT ON "users"
    WHEN (NEW."superuser" = 1 OR NEW."disabled" = 1 OR NEW."email" IS NOT NULL) AND ferrobase_auth_scope() = 0
    BEGIN SELECT RAISE(ABORT, 'auth_column'); END;
"#;

pub fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::builtin(), CORE).unwrap();
    schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), APP).unwrap()).unwrap();
    schema
}

pub fn users() -> CollectionName {
    CollectionName::parse("users").unwrap()
}

pub fn notes() -> CollectionName {
    CollectionName::parse("demo/notes").unwrap()
}

pub fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect()
}

pub fn text(value: &str) -> Value {
    Value::Text(value.into())
}

pub fn id(name: &str) -> String {
    test_id(name)
}

/// An insert of the user `name` with the fields `more`.
pub fn insert_user(name: &str, more: &[(&str, Value)]) -> Op {
    let mut row = row(more);
    row.insert("id".into(), text(&id(name)));
    Op::Insert { collection: users(), row }
}

/// What the database gave to its callbacks.
#[derive(Clone, Default)]
pub struct Seen {
    pub commits: Arc<Mutex<Vec<Arc<Commit>>>>,
    pub user_changes: Arc<Mutex<Vec<UserChange>>>,
}

impl Seen {
    pub fn commits(&self) -> Vec<Arc<Commit>> {
        self.commits.lock().unwrap().clone()
    }

    pub fn user_changes(&self) -> Vec<UserChange> {
        self.user_changes.lock().unwrap().clone()
    }
}

/// Opens the fixture in `dir` with the tables and the private objects, and with the guard on when `guard` is set.
pub fn open(dir: &Path, guard: bool) -> (Database, Seen) {
    open_with(dir, guard, schema())
}

/// [`open`] on `schema`: that of [`schema`] with more fields.
pub fn open_with(dir: &Path, guard: bool, schema: Schema) -> (Database, Seen) {
    let seen = Seen::default();
    let (commits, changes) = (seen.commits.clone(), seen.user_changes.clone());
    let options = Options {
        on_commit: Box::new(move |commit| commits.lock().unwrap().push(commit)),
        on_user_changes: Box::new(move |found| changes.lock().unwrap().extend(found)),
        durability: ferrobase_data::Durability::Off,
        ..Options::default()
    };
    let db = Database::open(&dir.join("db"), schema.clone(), options).unwrap();
    let ddl = crate::support::ddl(&schema);
    db.with_writer(move |conn| conn.execute_batch(&ddl).and_then(|()| conn.execute_batch(PRIVATE_DDL))).unwrap().unwrap();
    if guard {
        db.guard_auth(GUARD).unwrap();
    }
    (db, seen)
}
