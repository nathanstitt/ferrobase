//! The canonical DDL, the wanted shape, and `read_shape` of databases made by the canonical DDL and by hand.
mod support;

use std::collections::BTreeSet;

use ferrobase_data::{FieldType, PackageName, Schema};
use ferrobase_migrate::{
    Check, Column, DdlError, IndexShape, ObjectKind, Reference, SchemaObject, ShapeError, Table, compare, create_statements, read_shape,
    sql::literal, wanted_shape,
};
use proptest::prelude::*;
use rusqlite::{Connection, types::Value as Sql};
use support::{compiled, things};

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

/// Core `users` and `notes/notes` with every field type and option.
fn every_type() -> Schema {
    let mut schema = compiled(&PackageName::core(), &format!(r#""users":{{"fields":{{}},"indexes":[],{NO_RULES}}}"#));
    let fields = r#"
        "title": {"type": "text", "required": true},
        "count": {"type": "int", "required": false, "default": 0},
        "score": {"type": "real", "required": false},
        "ratio": {"type": "real", "required": true, "default": 0.5},
        "pinned": {"type": "bool", "required": false, "default": false},
        "archived": {"type": "bool", "required": false},
        "due": {"type": "date", "required": false},
        "state": {"type": "enum", "values": ["draft", "done"], "required": false, "default": "draft"},
        "mood": {"type": "enum", "values": ["a", "b"], "required": false},
        "data": {"type": "json", "required": false},
        "label": {"type": "text", "required": false, "default": "it's"},
        "owner": {"type": "relation", "target": "users", "onDelete": "cascade", "required": true},
        "parent": {"type": "relation", "target": "notes", "onDelete": "setNull", "required": false}"#;
    let indexes = r#"{"fields": ["owner"], "unique": false}, {"fields": ["owner", "title"], "unique": true}"#;
    let notes = compiled(
        &PackageName::parse("notes").expect("package"),
        &format!(r#""notes":{{"fields":{{{fields}}},"indexes":[{indexes}],{NO_RULES}}}"#),
    );
    schema.merge(notes).expect("merge");
    schema.validate().expect("valid");
    schema
}

const NOTES_DDL: &str = r#"CREATE TABLE "notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "archived" INTEGER CONSTRAINT "ck_notes_notes_archived" CHECK ("archived" IN (0, 1)),
    "count" INTEGER NOT NULL DEFAULT 0,
    "data" TEXT CONSTRAINT "ck_notes_notes_data" CHECK (json_valid("data")),
    "due" INTEGER,
    "label" TEXT NOT NULL DEFAULT 'it''s',
    "mood" TEXT CONSTRAINT "ck_notes_notes_mood" CHECK ("mood" IN ('a', 'b')),
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "parent" TEXT REFERENCES "notes_notes"("id") ON DELETE SET NULL,
    "pinned" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_pinned" CHECK ("pinned" IN (0, 1)),
    "ratio" REAL NOT NULL DEFAULT 0.5,
    "score" REAL,
    "state" TEXT NOT NULL DEFAULT 'draft' CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done')),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;"#;

fn database(statements: &[String]) -> Connection {
    let conn = Connection::open_in_memory().expect("open");
    for statement in statements {
        conn.execute_batch(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    conn
}

fn all_statements(schema: &Schema) -> Vec<String> {
    schema.collections.keys().flat_map(|name| create_statements(schema, &name.table()).expect("ddl")).collect()
}

/// The statements of each table, the tables in reverse name order.
fn reversed_statements(schema: &Schema) -> Vec<String> {
    schema.collections.keys().rev().flat_map(|name| create_statements(schema, &name.table()).expect("ddl")).collect()
}

#[test]
fn the_canonical_ddl_of_a_table_with_every_field_type() {
    assert_eq!(
        create_statements(&every_type(), "notes_notes").expect("ddl"),
        [
            NOTES_DDL.to_string(),
            r#"CREATE INDEX "ix_notes_notes_owner" ON "notes_notes" ("owner");"#.to_string(),
            r#"CREATE UNIQUE INDEX "ix_notes_notes_owner_title" ON "notes_notes" ("owner", "title");"#.to_string(),
        ]
    );
    assert_eq!(
        create_statements(&every_type(), "users").expect("ddl"),
        ["CREATE TABLE \"users\" (\n    \"id\" TEXT PRIMARY KEY NOT NULL,\n    \"_version\" INTEGER NOT NULL DEFAULT 1\n) STRICT;"]
    );
}

/// A column with no constraints; the tests set the rest.
fn column(name: &str, sql_type: &str, not_null: bool) -> Column {
    Column {
        name: name.into(),
        sql_type: sql_type.into(),
        not_null,
        default: None,
        primary_key: false,
        references: None,
        check: None,
        collation: None,
        generated: false,
    }
}

fn with_default(mut column: Column, default: &str) -> Column {
    column.default = Some(default.into());
    column
}

fn with_check(mut column: Column, table: &str, text: &str) -> Column {
    column.check = Some(Check { text: text.into(), name: Some(format!("ck_{table}_{}", column.name)) });
    column
}

fn with_reference(mut column: Column, table: &str, on_delete: &str) -> Column {
    column.references =
        Some(Reference { table: table.into(), column: "id".into(), on_delete: on_delete.into(), on_update: "NO ACTION".into() });
    column
}

fn id_and_version(fields: Vec<Column>) -> Vec<Column> {
    let mut id = column("id", "TEXT", true);
    id.primary_key = true;
    let mut columns = vec![id];
    columns.extend(fields);
    columns.push(with_default(column("_version", "INTEGER", true), "1"));
    columns
}

fn index(name: &str, columns: &[&str], unique: bool) -> IndexShape {
    IndexShape { name: name.into(), columns: columns.iter().map(|c| (*c).to_string()).collect(), unique, partial: None, special: None }
}

#[test]
fn the_wanted_shape_of_every_field_type_is_written_out() {
    let t = "notes_notes";
    let notes = Table {
        columns: id_and_version(vec![
            with_check(column("archived", "INTEGER", false), t, r#""archived" IN (0, 1)"#),
            with_default(column("count", "INTEGER", true), "0"),
            with_check(column("data", "TEXT", false), t, r#"json_valid("data")"#),
            column("due", "INTEGER", false),
            with_default(column("label", "TEXT", true), "'it''s'"),
            with_check(column("mood", "TEXT", false), t, r#""mood" IN ('a', 'b')"#),
            with_reference(column("owner", "TEXT", true), "users", "CASCADE"),
            with_reference(column("parent", "TEXT", false), "notes_notes", "SET NULL"),
            with_check(with_default(column("pinned", "INTEGER", true), "0"), t, r#""pinned" IN (0, 1)"#),
            with_default(column("ratio", "REAL", true), "0.5"),
            column("score", "REAL", false),
            with_check(with_default(column("state", "TEXT", true), "'draft'"), t, r#""state" IN ('draft', 'done')"#),
            column("title", "TEXT", true),
        ]),
        indexes: vec![index("ix_notes_notes_owner", &["owner"], false), index("ix_notes_notes_owner_title", &["owner", "title"], true)],
        checks: BTreeSet::new(),
        strict: true,
        without_rowid: false,
    };
    let users = Table { columns: id_and_version(vec![]), indexes: vec![], checks: BTreeSet::new(), strict: true, without_rowid: false };
    let wanted = wanted_shape(&every_type()).expect("shape");
    assert_eq!(wanted.tables.keys().collect::<Vec<_>>(), ["notes_notes", "users"]);
    assert_eq!(wanted.tables["notes_notes"], notes);
    assert_eq!(wanted.tables["users"], users);
    assert!(wanted.objects.is_empty());
    // The names of the checks and the indexes are as the DDL writes them (equality leaves them out).
    let read = &wanted.tables["notes_notes"];
    assert_eq!(read.column("pinned").and_then(|c| c.check.clone()).and_then(|c| c.name).as_deref(), Some("ck_notes_notes_pinned"));
    assert_eq!(read.indexes.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["ix_notes_notes_owner", "ix_notes_notes_owner_title"]);
}

#[test]
fn a_database_made_by_the_canonical_ddl_reads_as_the_wanted_shape() {
    let schema = every_type();
    let conn = database(&reversed_statements(&schema));
    let wanted = wanted_shape(&schema).expect("shape");
    assert_eq!(read_shape(&conn).expect("read"), wanted);
    assert_eq!(compare(&read_shape(&conn).expect("read"), &wanted), []);
}

#[test]
fn defaults_fill_a_row_and_nullable_checks_pass_null() {
    let conn = database(&all_statements(&every_type()));
    conn.execute_batch("INSERT INTO users (id) VALUES ('u'); INSERT INTO notes_notes (id, title, owner) VALUES ('n', 't', 'u');")
        .expect("insert with defaults");
    let row: Vec<Sql> = conn
        .query_row("SELECT count, label, pinned, ratio, state, _version, archived, mood, data FROM notes_notes", [], |r| {
            (0..9).map(|i| r.get(i)).collect()
        })
        .expect("select");
    assert_eq!(
        row,
        [
            Sql::Integer(0),
            Sql::Text("it's".into()),
            Sql::Integer(0),
            Sql::Real(0.5),
            Sql::Text("draft".into()),
            Sql::Integer(1),
            Sql::Null,
            Sql::Null,
            Sql::Null
        ]
    );
}

#[test]
fn null_passes_each_check_of_the_canonical_ddl() {
    // The SQLite facts that the nullable checks rely on: a CHECK that is NULL passes.
    let conn = Connection::open_in_memory().expect("open");
    let facts: (Option<i64>, Option<i64>) =
        conn.query_row("SELECT json_valid(NULL), NULL IN (0, 1)", [], |r| Ok((r.get(0)?, r.get(1)?))).expect("select");
    assert_eq!(facts, (None, None));
    let conn = database(&all_statements(&every_type()));
    conn.execute_batch(
        "INSERT INTO users (id) VALUES ('u');
         INSERT INTO notes_notes (id, title, owner, archived, mood, data) VALUES ('n', 't', 'u', NULL, NULL, NULL);",
    )
    .expect("null in nullable bool, enum and json");
}

#[test]
fn each_check_refuses_a_value_outside_its_field_type_and_names_its_constraint() {
    let conn = database(&all_statements(&every_type()));
    conn.execute_batch("INSERT INTO users (id) VALUES ('u')").expect("user");
    for (column, value, constraint) in [
        ("archived", "2", "ck_notes_notes_archived"),
        ("pinned", "-1", "ck_notes_notes_pinned"),
        ("mood", "'c'", "ck_notes_notes_mood"),
        ("state", "'Draft'", "ck_notes_notes_state"),
        ("data", "'{'", "ck_notes_notes_data"),
    ] {
        let error = conn
            .execute_batch(&format!("INSERT INTO notes_notes (id, title, owner, {column}) VALUES ('x', 't', 'u', {value})"))
            .expect_err(column);
        assert!(error.to_string().contains(constraint), "{column}: {error}");
    }
}

#[test]
fn a_table_can_reference_a_table_that_does_not_exist_yet() {
    let schema = every_type();
    let conn = database(&create_statements(&schema, "notes_notes").expect("ddl"));
    let shape = read_shape(&conn).expect("read");
    assert_eq!(shape.tables["notes_notes"].column("owner").and_then(|c| c.references.clone()).map(|r| r.table).as_deref(), Some("users"));
}

#[test]
fn two_indexes_with_one_name_are_an_error() {
    let mut schema = things();
    let things = schema.collections.values_mut().find(|c| c.fields.contains_key("title")).expect("things");
    things.indexes.push(ferrobase_data::Index { fields: vec!["title".into()], unique: false });
    assert_eq!(
        create_statements(&schema, "app_things"),
        Err(DdlError::DuplicateIndex { table: "app_things".into(), name: "ix_app_things_title".into() })
    );
    assert!(matches!(wanted_shape(&schema), Err(ShapeError::Ddl(DdlError::DuplicateIndex { .. }))));
}

#[test]
fn a_table_that_no_collection_has_is_an_error() {
    assert_eq!(create_statements(&things(), "app_other"), Err(DdlError::NoTable { table: "app_other".into() }));
}

#[test]
fn a_shape_splits_by_package() {
    let schema = things();
    let conn = database(&all_statements(&schema));
    conn.execute_batch(
        "CREATE TABLE app_old (id TEXT PRIMARY KEY) STRICT;
         CREATE TABLE misc (id TEXT PRIMARY KEY) STRICT;
         CREATE TABLE other_x (id TEXT PRIMARY KEY) STRICT;
         CREATE TRIGGER app_trigger AFTER INSERT ON users BEGIN SELECT 1; END;
         CREATE VIEW app_view AS SELECT 1;",
    )
    .expect("extras");
    let shape = read_shape(&conn).expect("read");
    let app = shape.for_package(&schema, &PackageName::parse("app").expect("package"));
    assert_eq!(app.tables.keys().collect::<Vec<_>>(), ["app_old", "app_things"]);
    assert_eq!(app.objects.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["app_view"]);
    let core = shape.for_package(&schema, &PackageName::core());
    // `other` is not a package of the schema, so its table counts as core.
    assert_eq!(core.tables.keys().collect::<Vec<_>>(), ["misc", "other_x", "users"]);
    assert_eq!(core.objects.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["app_trigger"]);
    let wanted = wanted_shape(&schema).expect("shape");
    assert_eq!(wanted.for_package(&schema, &PackageName::core()).tables.keys().collect::<Vec<_>>(), ["users"]);
}

#[test]
fn ledgers_and_sqlite_tables_are_not_read_and_other_objects_are_listed() {
    let conn = database(&all_statements(&things()));
    conn.execute_batch(
        "CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         CREATE TABLE _migrations (package TEXT NOT NULL, name TEXT NOT NULL, PRIMARY KEY (package, name));
         CREATE TABLE counters (n INTEGER PRIMARY KEY AUTOINCREMENT);
         CREATE VIEW v AS SELECT id FROM app_things;
         CREATE TRIGGER t AFTER INSERT ON app_things BEGIN SELECT 1; END;
         CREATE VIRTUAL TABLE app_search USING fts5(body);",
    )
    .expect("extras");
    let shape = read_shape(&conn).expect("read");
    assert_eq!(
        shape.tables.keys().collect::<Vec<_>>(),
        ["app_things", "counters", "users"],
        "no _meta, sqlite_sequence or fts shadow table"
    );
    assert_eq!(
        shape.objects,
        [
            SchemaObject { kind: ObjectKind::View, name: "v".into(), table: "v".into() },
            SchemaObject { kind: ObjectKind::Trigger, name: "t".into(), table: "app_things".into() },
            SchemaObject { kind: ObjectKind::VirtualTable, name: "app_search".into(), table: "app_search".into() },
        ]
    );
}

/// The canonical SQL of `app_things` with each `(from, to)` replaced; each `from` must occur.
fn edited(edits: &[(&str, &str)]) -> String {
    let mut sql = create_statements(&things(), "app_things").expect("ddl").join("\n");
    for (from, to) in edits {
        assert!(sql.contains(from), "the canonical DDL has no {from:?}:\n{sql}");
        sql = sql.replacen(from, to, 1);
    }
    sql
}

/// The shape of a database with the canonical `users` and the given SQL.
fn shape_of(sql: &str) -> Result<ferrobase_migrate::Shape, ShapeError> {
    let schema = things();
    let conn = database(&create_statements(&schema, "users").expect("ddl"));
    conn.execute_batch(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    read_shape(&conn)
}

fn assert_equal_to_canonical(sql: &str) {
    let current = shape_of(sql).expect("read");
    let wanted = wanted_shape(&things()).expect("shape");
    assert_eq!(compare(&current, &wanted), [], "{sql}");
    assert_eq!(current, wanted, "{sql}");
}

#[test]
fn a_hand_written_table_in_another_form_reads_as_the_canonical_shape() {
    // Other letter case and spacing, comments, bare, back-ticked and bracketed names, another column
    // order, unnamed checks with other spacing and redundant parentheses, REFERENCES with no column,
    // INT for INTEGER, a column UNIQUE for the unique index, another index name, DEFAULT (0) and +0.
    assert_equal_to_canonical(
        "create table app_things (
            -- the key
            id text primary key not null,
            title   TEXT   NOT NULL UNIQUE,  /* a unique column, not an index */
            `state` text check(state in ('a','b')),
            [owner] text references users on delete restrict,
            flag int not null default (0) check ((flag IN (0, 1))),
            label TEXT NOT NULL DEFAULT 'x',
            n INT NOT NULL DEFAULT +0,
            data TEXT CHECK(JSON_VALID(data)),
            _version integer not null default 1
        ) strict;
        create index things_by_owner on app_things(owner, state);",
    );
}

#[test]
fn a_hand_written_table_with_table_constraints_reads_as_the_canonical_shape() {
    assert_equal_to_canonical(
        r#"CREATE TABLE "app_things" ("id" TEXT NOT NULL, "data" TEXT, "flag" INTEGER NOT NULL DEFAULT 0, "label" TEXT NOT NULL DEFAULT 'x',
            "n" INTEGER NOT NULL DEFAULT 0, "owner" TEXT, "state" TEXT, "title" TEXT NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY ("id"), CHECK (flag IN (0,1)), CONSTRAINT other_name CHECK (json_valid(data)), CHECK ("state" IN ('a', 'b')),
            FOREIGN KEY (owner) REFERENCES users(id) ON DELETE RESTRICT, UNIQUE (title)) STRICT;
           CREATE INDEX "x" ON app_things ("owner", "state");"#,
    );
}

#[test]
fn columns_added_later_read_as_the_canonical_shape() {
    // ALTER TABLE ADD COLUMN appends: the column order differs from a new table's.
    let sql = edited(&[("    \"data\" TEXT CONSTRAINT \"ck_app_things_data\" CHECK (json_valid(\"data\")),\n", "")]);
    assert_equal_to_canonical(&format!(
        "{sql}\nALTER TABLE app_things ADD COLUMN \"data\" TEXT CONSTRAINT \"ck_app_things_data\" CHECK (json_valid(\"data\"));"
    ));
}

#[test]
fn a_composite_foreign_key_is_a_read_error() {
    let sql = edited(&[(
        "\"_version\" INTEGER NOT NULL DEFAULT 1\n)",
        "\"_version\" INTEGER NOT NULL DEFAULT 1,\n    FOREIGN KEY (\"owner\", \"state\") REFERENCES \"pairs\"(\"a\", \"b\")\n)",
    )]);
    let error = shape_of(&sql).expect_err("composite");
    assert!(matches!(&error, ShapeError::CompositeForeignKey { table } if table == "app_things"), "{error:?}");
    assert_eq!(error.to_string(), "the table app_things has a foreign key of more than one column, which Ferrobase does not support");
}

#[test]
fn a_column_with_two_foreign_keys_is_a_read_error() {
    let sql = edited(&[(
        "\"_version\" INTEGER NOT NULL DEFAULT 1\n)",
        "\"_version\" INTEGER NOT NULL DEFAULT 1,\n    FOREIGN KEY (\"owner\") REFERENCES \"other\"(\"id\")\n)",
    )]);
    let error = shape_of(&sql).expect_err("two keys");
    assert_eq!(error.to_string(), "the column app_things.owner has more than one foreign key, which Ferrobase does not support");
}

#[test]
fn a_reference_with_no_column_to_a_table_with_no_single_key_is_a_read_error() {
    let sql = edited(&[("REFERENCES \"users\"(\"id\")", "REFERENCES \"pairs\"")]);
    let error = shape_of(&format!("CREATE TABLE pairs (a TEXT, b TEXT, PRIMARY KEY (a, b));\n{sql}")).expect_err("unresolved");
    assert_eq!(
        error.to_string(),
        "the column app_things.owner references pairs with no column, and pairs has no single-column primary key"
    );
}

/// The SQL type, the `NOT NULL`, the default and the reference that the canonical DDL gives each field.
fn assert_columns_follow_the_schema(shape: &ferrobase_migrate::Shape, schema: &Schema) {
    for (name, collection) in &schema.collections {
        let table = &shape.tables[&name.table()];
        assert_eq!(table.columns.len(), collection.fields.len() + 1, "{name}: the fields and _version");
        assert_eq!(table.indexes.len(), collection.indexes.len(), "{name}");
        for (field_name, field) in &collection.fields {
            let column = table.column(field_name).unwrap_or_else(|| panic!("{name}.{field_name}"));
            let sql_type = match field.field_type {
                FieldType::Int | FieldType::Bool | FieldType::Date => "INTEGER",
                FieldType::Real => "REAL",
                _ => "TEXT",
            };
            assert_eq!(column.sql_type, sql_type, "{name}.{field_name}");
            assert_eq!(column.not_null, !field.nullable(), "{name}.{field_name}");
            let default = field.default.as_ref().map(|value| {
                let text = literal(value).expect("literal");
                text.strip_prefix('(').and_then(|t| t.strip_suffix(')')).map_or(text.clone(), str::to_string)
            });
            assert_eq!(column.default, default, "{name}.{field_name}");
            let wants_check = matches!(field.field_type, FieldType::Bool | FieldType::Enum(_) | FieldType::Json);
            assert_eq!(column.check.is_some(), wants_check, "{name}.{field_name}");
            let target = match &field.field_type {
                FieldType::Relation { target, .. } => Some(target.table()),
                _ => None,
            };
            assert_eq!(column.references.as_ref().map(|r| r.table.clone()), target, "{name}.{field_name}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn the_canonical_ddl_of_any_schema_reads_back_as_the_wanted_shape(schema in support::schema()) {
        let wanted = wanted_shape(&schema).expect("wanted shape");
        assert_columns_follow_the_schema(&wanted, &schema);
        // Another order of the tables gives the same shape.
        let current = read_shape(&database(&reversed_statements(&schema))).expect("read");
        prop_assert_eq!(compare(&current, &wanted), []);
        prop_assert_eq!(current, wanted);
    }
}
