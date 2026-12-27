//! The canonical DDL, the wanted shape, and `read_shape` of databases made by the canonical DDL and by hand.
use crate::support;

use std::collections::BTreeSet;

use ferrobase_data::{FieldType, PackageName, Schema, test_id};
use ferrobase_migrate::{
    Check, Column, DdlError, IndexShape, ObjectKind, Reference, SEQ_COLUMN, SchemaObject, ShapeError, Table, compare, create_statements,
    read_shape, seq_index_name,
    sql::{ident, literal},
    wanted_shape,
};
use proptest::prelude::*;
use rusqlite::{Connection, types::Value as Sql};
use support::{compiled, things};

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

/// Core `users` and `notes/notes` with every field type and option.
fn every_type() -> Schema {
    let mut schema = compiled(&PackageName::builtin(), &format!(r#""users":{{"fields":{{}},"indexes":[],{NO_RULES}}}"#));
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
    "count" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_count" CHECK ("count" BETWEEN -9007199254740991 AND 9007199254740991),
    "data" TEXT CONSTRAINT "ck_notes_notes_data" CHECK (json_valid("data")),
    "due" INTEGER CONSTRAINT "ck_notes_notes_due" CHECK ("due" BETWEEN -8640000000000000 AND 8640000000000000),
    "label" TEXT NOT NULL DEFAULT 'it''s',
    "mood" TEXT CONSTRAINT "ck_notes_notes_mood" CHECK ("mood" IN ('a', 'b')),
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "parent" TEXT REFERENCES "notes_notes"("id") ON DELETE SET NULL,
    "pinned" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_pinned" CHECK ("pinned" IN (0, 1)),
    "ratio" REAL NOT NULL DEFAULT 0.5,
    "score" REAL,
    "state" TEXT NOT NULL DEFAULT 'draft' CONSTRAINT "ck_notes_notes_state" CHECK ("state" IN ('draft', 'done')),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;"#;

fn database(statements: &[String]) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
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
            r#"CREATE INDEX "ix_notes_notes:owner" ON "notes_notes" ("owner");"#.to_string(),
            r#"CREATE UNIQUE INDEX "ix_notes_notes:owner,title" ON "notes_notes" ("owner", "title");"#.to_string(),
            r#"CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");"#.to_string(),
        ]
    );
    assert_eq!(
        create_statements(&every_type(), "users").expect("ddl"),
        [
            "CREATE TABLE \"users\" (\n    \"id\" TEXT PRIMARY KEY NOT NULL,\n    \"_version\" INTEGER NOT NULL DEFAULT 1,\n    \"_seq\" INTEGER NOT NULL DEFAULT 0\n) STRICT;",
            "CREATE INDEX \"ix_users:_seq\" ON \"users\" (\"_seq\");",
        ]
    );
    assert_eq!((SEQ_COLUMN, seq_index_name("notes_notes")), ("_seq", "ix_notes_notes:_seq".to_string()));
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
        clauses: BTreeSet::new(),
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
    columns.push(with_default(column("_seq", "INTEGER", true), "0"));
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
            with_check(with_default(column("count", "INTEGER", true), "0"), t, r#""count" BETWEEN -9007199254740991 AND 9007199254740991"#),
            with_check(column("data", "TEXT", false), t, r#"json_valid("data")"#),
            with_check(column("due", "INTEGER", false), t, r#""due" BETWEEN -8640000000000000 AND 8640000000000000"#),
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
        indexes: vec![
            index("ix_notes_notes:_seq", &["_seq"], false),
            index("ix_notes_notes:owner", &["owner"], false),
            index("ix_notes_notes:owner,title", &["owner", "title"], true),
        ],
        checks: BTreeSet::new(),
        strict: true,
        without_rowid: false,
        search: Vec::new(),
    };
    let users = Table {
        columns: id_and_version(vec![]),
        indexes: vec![index("ix_users:_seq", &["_seq"], false)],
        checks: BTreeSet::new(),
        strict: true,
        without_rowid: false,
        search: Vec::new(),
    };
    let wanted = wanted_shape(&every_type()).expect("shape");
    assert_eq!(wanted.tables.keys().collect::<Vec<_>>(), ["notes_notes", "users"]);
    assert_eq!(wanted.tables["notes_notes"], notes);
    assert_eq!(wanted.tables["users"], users);
    assert!(wanted.objects.is_empty());
    // The names of the checks and the indexes are as the DDL writes them (equality leaves them out).
    let read = &wanted.tables["notes_notes"];
    assert_eq!(read.column("pinned").and_then(|c| c.check.clone()).and_then(|c| c.name).as_deref(), Some("ck_notes_notes_pinned"));
    assert_eq!(
        read.indexes.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        ["ix_notes_notes:_seq", "ix_notes_notes:owner", "ix_notes_notes:owner,title"]
    );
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
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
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
    for (column, statement, constraint) in [
        ("archived", "INSERT INTO notes_notes (id, title, owner, archived) VALUES ('x', 't', 'u', 2)", "ck_notes_notes_archived"),
        ("pinned", "INSERT INTO notes_notes (id, title, owner, pinned) VALUES ('x', 't', 'u', -1)", "ck_notes_notes_pinned"),
        ("mood", "INSERT INTO notes_notes (id, title, owner, mood) VALUES ('x', 't', 'u', 'c')", "ck_notes_notes_mood"),
        ("state", "INSERT INTO notes_notes (id, title, owner, state) VALUES ('x', 't', 'u', 'Draft')", "ck_notes_notes_state"),
        ("data", "INSERT INTO notes_notes (id, title, owner, data) VALUES ('x', 't', 'u', '{')", "ck_notes_notes_data"),
    ] {
        let error = conn.execute_batch(statement).expect_err(column);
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
        create_statements(&schema, "demo_things"),
        Err(DdlError::DuplicateIndex { table: "demo_things".into(), name: "ix_demo_things:title".into() })
    );
    assert!(matches!(wanted_shape(&schema), Err(ShapeError::Ddl(DdlError::DuplicateIndex { .. }))));
}

#[test]
fn a_table_that_no_collection_has_is_an_error() {
    assert_eq!(create_statements(&things(), "demo_other"), Err(DdlError::NoTable { table: "demo_other".into() }));
}

#[test]
fn a_shape_splits_by_package() {
    let schema = things();
    let conn = database(&all_statements(&schema));
    conn.execute_batch(
        "CREATE TABLE demo_old (id TEXT PRIMARY KEY) STRICT;
         CREATE TABLE misc (id TEXT PRIMARY KEY) STRICT;
         CREATE TABLE other_x (id TEXT PRIMARY KEY) STRICT;
         CREATE TRIGGER demo_trigger AFTER INSERT ON users BEGIN SELECT 1; END;
         CREATE VIEW demo_view AS SELECT 1;",
    )
    .expect("extras");
    let shape = read_shape(&conn).expect("read");
    let app = shape.for_package(&schema, &PackageName::parse("demo").expect("package"));
    assert_eq!(app.tables.keys().collect::<Vec<_>>(), ["demo_old", "demo_things"]);
    assert_eq!(app.objects.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["demo_view"]);
    let core = shape.for_package(&schema, &PackageName::builtin());
    // `other` is not a package of the schema, so its table counts as core.
    assert_eq!(core.tables.keys().collect::<Vec<_>>(), ["misc", "other_x", "users"]);
    assert_eq!(core.objects.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["demo_trigger"]);
    let wanted = wanted_shape(&schema).expect("shape");
    assert_eq!(wanted.for_package(&schema, &PackageName::builtin()).tables.keys().collect::<Vec<_>>(), ["users"]);
}

#[test]
fn ledgers_and_sqlite_tables_are_not_read_and_other_objects_are_listed() {
    let conn = database(&all_statements(&things()));
    conn.execute_batch(
        "CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         CREATE TABLE _migrations (package TEXT NOT NULL, name TEXT NOT NULL, PRIMARY KEY (package, name));
         CREATE TABLE counters (n INTEGER PRIMARY KEY AUTOINCREMENT);
         CREATE VIEW v AS SELECT id FROM demo_things;
         CREATE TRIGGER t AFTER INSERT ON demo_things BEGIN SELECT 1; END;
         CREATE VIRTUAL TABLE demo_search USING fts5(body);",
    )
    .expect("extras");
    let shape = read_shape(&conn).expect("read");
    assert_eq!(
        shape.tables.keys().collect::<Vec<_>>(),
        ["counters", "demo_things", "users"],
        "no _meta, sqlite_sequence or fts shadow table"
    );
    assert_eq!(
        shape.objects,
        [
            SchemaObject { kind: ObjectKind::View, name: "v".into(), table: "v".into() },
            SchemaObject { kind: ObjectKind::Trigger, name: "t".into(), table: "demo_things".into() },
            SchemaObject { kind: ObjectKind::VirtualTable, name: "demo_search".into(), table: "demo_search".into() },
        ]
    );
}

/// The canonical SQL of `demo_things` with each `(from, to)` replaced; each `from` must occur. The text is the
/// output of the DDL generator under test, edited into the input of the shape reader under test.
fn edited(edits: &[(&str, &str)]) -> String {
    let mut sql = create_statements(&things(), "demo_things").expect("ddl").join("\n");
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
    // order, unnamed checks with other spacing, redundant parentheses and a `+` before a number, REFERENCES with no column,
    // INT for INTEGER, a column UNIQUE for the unique index, another index name, DEFAULT (0) and +0.
    assert_equal_to_canonical(
        "create table demo_things (
            -- the key
            id text primary key not null,
            title   TEXT   NOT NULL UNIQUE,  /* a unique column, not an index */
            `state` text check(state in ('a','b')),
            [owner] text references users on delete restrict,
            flag int not null default (0) check ((flag IN (0, 1))),
            label TEXT NOT NULL DEFAULT 'x',
            n INT NOT NULL DEFAULT +0 check (n between -9007199254740991 and +9007199254740991),
            data TEXT CHECK(JSON_VALID(data)),
            _version integer not null default 1,
            _seq integer not null default 0
        ) strict;
        create index things_by_owner on demo_things(owner, state);
        create index by_seq on demo_things(_seq);",
    );
}

#[test]
fn a_hand_written_table_with_table_constraints_reads_as_the_canonical_shape() {
    assert_equal_to_canonical(
        r#"CREATE TABLE "demo_things" ("id" TEXT NOT NULL, "data" TEXT, "flag" INTEGER NOT NULL DEFAULT 0, "label" TEXT NOT NULL DEFAULT 'x',
            "n" INTEGER NOT NULL DEFAULT 0, "owner" TEXT, "state" TEXT, "title" TEXT NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1,
            "_seq" INTEGER NOT NULL DEFAULT 0, PRIMARY KEY ("id"), CHECK (flag IN (0,1)), CHECK ((n BETWEEN -9007199254740991 AND 9007199254740991)), CONSTRAINT other_name CHECK (json_valid(data)), CHECK ("state" IN ('a', 'b')),
            FOREIGN KEY (owner) REFERENCES users(id) ON DELETE RESTRICT, UNIQUE (title)) STRICT;
           CREATE INDEX "x" ON demo_things ("owner", "state"); CREATE INDEX "y" ON demo_things ("_seq");"#,
    );
}

#[test]
fn columns_added_later_read_as_the_canonical_shape() {
    // ALTER TABLE ADD COLUMN appends: the column order differs from a new table's.
    let sql = edited(&[("    \"data\" TEXT CONSTRAINT \"ck_demo_things_data\" CHECK (json_valid(\"data\")),\n", "")]);
    assert_equal_to_canonical(&format!(
        "{sql}\nALTER TABLE demo_things ADD COLUMN \"data\" TEXT CONSTRAINT \"ck_demo_things_data\" CHECK (json_valid(\"data\"));"
    ));
}

#[test]
fn a_composite_foreign_key_is_a_read_error() {
    let sql = edited(&[(
        "\"_seq\" INTEGER NOT NULL DEFAULT 0\n)",
        "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    FOREIGN KEY (\"owner\", \"state\") REFERENCES \"pairs\"(\"a\", \"b\")\n)",
    )]);
    let error = shape_of(&sql).expect_err("composite");
    assert!(matches!(&error, ShapeError::CompositeForeignKey { table } if table == "demo_things"), "{error:?}");
    assert_eq!(error.to_string(), "the table demo_things has a foreign key of more than one column, which Ferrobase does not support");
}

#[test]
fn a_column_with_two_foreign_keys_is_a_read_error() {
    let sql = edited(&[(
        "\"_seq\" INTEGER NOT NULL DEFAULT 0\n)",
        "\"_seq\" INTEGER NOT NULL DEFAULT 0,\n    FOREIGN KEY (\"owner\") REFERENCES \"other\"(\"id\")\n)",
    )]);
    let error = shape_of(&sql).expect_err("two keys");
    assert_eq!(error.to_string(), "the column demo_things.owner has more than one foreign key, which Ferrobase does not support");
}

#[test]
fn a_reference_with_no_column_to_a_table_with_no_single_key_is_a_read_error() {
    let sql = edited(&[("REFERENCES \"users\"(\"id\")", "REFERENCES \"pairs\"")]);
    let error = shape_of(&format!("CREATE TABLE pairs (a TEXT, b TEXT, PRIMARY KEY (a, b));\n{sql}")).expect_err("unresolved");
    assert_eq!(
        error.to_string(),
        "the column demo_things.owner references pairs with no column, and pairs has no single-column primary key"
    );
}

/// The SQL type, the `NOT NULL`, the default and the reference that the canonical DDL gives each field.
fn assert_columns_follow_the_schema(shape: &ferrobase_migrate::Shape, schema: &Schema) {
    for (name, collection) in &schema.collections {
        let table = &shape.tables[&name.table()];
        assert_eq!(table.columns.len(), collection.fields.len() + 2, "{name}: the fields, _version and _seq");
        assert_eq!(table.indexes.len(), collection.indexes.len() + 1, "{name}: the schema's indexes and the one on _seq");
        for (field_name, field) in &collection.fields {
            let column = table.column(field_name).unwrap_or_else(|| panic!("{name}.{field_name}"));
            let sql_type = match field.field_type {
                FieldType::Int | FieldType::Bool | FieldType::Date => "INTEGER",
                FieldType::Real => "REAL",
                _ => "TEXT",
            };
            assert_eq!(column.sql_type, sql_type, "{name}.{field_name}");
            assert_eq!(column.not_null, !field.nullable(), "{name}.{field_name}");
            let default = field.default.as_ref().map(|value| literal(value).expect("literal"));
            assert_eq!(column.default, default, "{name}.{field_name}");
            let wants_check =
                matches!(field.field_type, FieldType::Bool | FieldType::Enum(_) | FieldType::Json | FieldType::Int | FieldType::Date);
            assert_eq!(column.check.is_some(), wants_check, "{name}.{field_name}");
            let target = match &field.field_type {
                FieldType::Relation { target, .. } => Some(target.table()),
                _ => None,
            };
            assert_eq!(column.references.as_ref().map(|r| r.table.clone()), target, "{name}.{field_name}");
        }
    }
}

/// A value that is not null and fits the field: for a relation, an id that no row has.
fn sample(field: &ferrobase_data::Field) -> String {
    match &field.field_type {
        FieldType::Text => "'v'".into(),
        FieldType::Int | FieldType::Date => "7".into(),
        FieldType::Real => "1.5".into(),
        FieldType::Bool => "1".into(),
        FieldType::Enum(values) => literal(&ferrobase_data::Value::Text(values[0].clone())).expect("literal"),
        FieldType::Json => "'[1]'".into(),
        FieldType::Relation { .. } => literal(&ferrobase_data::Value::Text(test_id("missing"))).expect("literal"),
        FieldType::File(_) | FieldType::Yjs(_) => literal(&ferrobase_data::Value::Text(test_id("file"))).expect("literal"),
    }
}

/// `INSERT` of a row with the id `test_id(id)`: each field that cannot hold null and has no default gets its
/// sample, then `overrides` (field name, SQL value) replace or add values. The property test runs it over random
/// schemas, so its table and column names cannot be static; they are quoted by the production `ident` and the values
/// are the SQL literals of the production `literal`, as the product writes them.
fn insert(table: &str, collection: &ferrobase_data::Collection, id: &str, overrides: &[(&str, String)]) -> String {
    let mut values: Vec<(String, String)> = vec![("id".into(), literal(&ferrobase_data::Value::Text(test_id(id))).expect("literal"))];
    for (name, field) in &collection.fields {
        if name != "id" && field.required && field.default.is_none() {
            values.push((name.clone(), sample(field)));
        }
    }
    for (name, value) in overrides {
        values.retain(|(existing, _)| existing != name);
        values.push(((*name).to_string(), value.clone()));
    }
    let columns: Vec<String> = values.iter().map(|(name, _)| ident(name)).collect();
    let values: Vec<&str> = values.iter().map(|(_, value)| value.as_str()).collect();
    format!("INSERT INTO {} ({}) VALUES ({})", ident(table), columns.join(", "), values.join(", "))
}

/// Runs `body` in a transaction with deferred foreign keys, then rolls it back.
fn in_rolled_back_transaction<T>(conn: &Connection, body: impl FnOnce() -> T) -> T {
    conn.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON;").expect("begin");
    let result = body();
    conn.execute_batch("ROLLBACK").expect("rollback");
    result
}

fn error_of(conn: &Connection, sql: &str) -> String {
    conn.execute_batch(sql).err().map_or_else(|| format!("no error: {sql}"), |e| e.to_string())
}

/// Facts of the database that the canonical DDL builds, found by writes and not by `read_shape`:
/// each default fills a row, each `NOT NULL` refuses null, each `CHECK` refuses a value outside the
/// field type, each foreign key refuses a missing parent, and each unique index refuses a duplicate. The statements
/// are made for random schemas from the production `ident` and `literal` (see `insert`), so they are not static.
fn assert_the_database_enforces_the_schema(conn: &Connection, schema: &Schema) {
    let on: bool = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).expect("pragma");
    assert!(on, "foreign keys are on");
    for (name, collection) in &schema.collections {
        let table = name.table();
        let required_relations =
            collection.fields.values().filter(|f| matches!(f.field_type, FieldType::Relation { .. }) && !f.nullable()).count();
        in_rolled_back_transaction(conn, || {
            conn.execute_batch(&insert(&table, collection, "d", &[])).unwrap_or_else(|e| panic!("{table}: {e}"));
            for (field_name, field) in &collection.fields {
                let Some(default) = &field.default else { continue };
                let sql = format!("SELECT {} IS {} FROM {}", ident(field_name), literal(default).expect("literal"), ident(&table));
                let same: bool = conn.query_row(&sql, [], |r| r.get(0)).expect("select");
                assert!(same, "{table}.{field_name}: the default");
            }
            let violations: i64 =
                conn.query_row("SELECT count(*) FROM pragma_foreign_key_check(?1)", [&table], |r| r.get(0)).expect("check");
            assert_eq!(violations, i64::try_from(required_relations).expect("count"), "{table}: each required relation to a missing row");
        });
        for (field_name, field) in collection.fields.iter().filter(|(n, _)| *n != "id") {
            let error = |value: String| {
                in_rolled_back_transaction(conn, || error_of(conn, &insert(&table, collection, "x", &[(field_name, value)])))
            };
            if !field.nullable() {
                assert!(error("NULL".into()).contains("NOT NULL constraint failed"), "{table}.{field_name}");
            }
            let bad = match &field.field_type {
                FieldType::Bool => Some("2"),
                FieldType::Enum(_) => Some("'not a value'"),
                FieldType::Json => Some("'{'"),
                _ => None,
            };
            if let Some(bad) = bad {
                let message = error(bad.into());
                assert!(message.contains(&format!("CHECK constraint failed: ck_{table}_{field_name}")), "{table}.{field_name}: {message}");
            }
            if matches!(field.field_type, FieldType::Relation { .. }) {
                // Each required relation points to a missing row, and now this one too.
                let violations: i64 = in_rolled_back_transaction(conn, || {
                    conn.execute_batch(&insert(&table, collection, "x", &[(field_name, sample(field))])).expect("insert");
                    conn.query_row("SELECT count(*) FROM pragma_foreign_key_check(?1)", [&table], |r| r.get(0)).expect("check")
                });
                let expected = required_relations + usize::from(field.nullable());
                assert_eq!(violations, i64::try_from(expected).expect("count"), "{table}.{field_name}");
                let message = error_of(conn, &insert(&table, collection, "x", &[(field_name, sample(field))]));
                assert!(message.contains("FOREIGN KEY constraint failed"), "{table}.{field_name}: {message}");
            }
        }
        for index in collection.indexes.iter().filter(|index| index.unique) {
            let values: Vec<(&str, String)> = index.fields.iter().map(|f| (f.as_str(), sample(&collection.fields[f]))).collect();
            let message = in_rolled_back_transaction(conn, || {
                conn.execute_batch(&insert(&table, collection, "a", &values)).expect("first");
                error_of(conn, &insert(&table, collection, "b", &values))
            });
            assert!(message.contains("UNIQUE constraint failed"), "{table} {:?}: {message}", index.fields);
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
        let conn = database(&reversed_statements(&schema));
        assert_the_database_enforces_the_schema(&conn, &schema);
        let current = read_shape(&conn).expect("read");
        prop_assert_eq!(compare(&current, &wanted), []);
        prop_assert_eq!(current, wanted);
    }
}

#[test]
fn a_trigger_with_the_name_of_a_table_does_not_change_how_the_table_reads() {
    // Triggers have their own namespace: a trigger can have the name of a table. Its SQL must not be
    // read as the table's. The trigger is created first, so a lookup by name alone finds it first.
    let schema = things();
    let conn = database(&create_statements(&schema, "users").expect("ddl"));
    conn.execute_batch(
        "CREATE TABLE side (id TEXT PRIMARY KEY);
         CREATE TRIGGER demo_things AFTER INSERT ON side BEGIN SELECT 1; END;",
    )
    .expect("trigger");
    for statement in create_statements(&schema, "demo_things").expect("ddl") {
        conn.execute_batch(&statement).expect("table");
    }
    let shape = read_shape(&conn).expect("read");
    let wanted = wanted_shape(&schema).expect("shape");
    assert_eq!(shape.tables["demo_things"], wanted.tables["demo_things"]);
    assert!(shape.objects.iter().any(|o| o.name == "demo_things" && o.table == "side"), "{:?}", shape.objects);
}

#[test]
fn the_canonical_ddl_has_no_clauses() {
    let wanted = wanted_shape(&every_type()).expect("shape");
    for table in wanted.tables.values() {
        for column in &table.columns {
            assert!(column.clauses.is_empty(), "{}: {:?}", column.name, column.clauses);
        }
    }
}
