//! The generator: fixed cases compared with the files under `tests/expected/`, the changes that need a
//! decision, the data that a table rebuild keeps, literals that look like SQL, every cast, and the
//! facts about SQLite that the rebuild relies on.
//!
//! Every migration runs through [`apply`], which runs statements as the runner does. Set
//! `FERROBASE_BLESS=1` to write the expected files again; review the diff by eye.

use std::collections::BTreeMap;

use ferrobase_data::{PackageName, Schema, test_id};
use ferrobase_migrate::{
    Decisions, Down, FileStep, GenerateError, Migration, Needed, compare, create_statements, generate, generate_part, parse, read_shape,
    render, run_statements, wanted_shape,
};
use rusqlite::{Connection, types::Value as Sql};

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;

fn package() -> PackageName {
    PackageName::parse("notes").expect("package")
}

/// Core `users` and the given collections of the package `notes`: `(name, fields, indexes)`, each as
/// the JSON text inside its braces or brackets.
fn schema(collections: &[(&str, &str, &str)]) -> Schema {
    let compiled = |package: &PackageName, body: &str| {
        Schema::from_compiled(package, &format!(r#"{{"formatVersion":7,"collections":{{{body}}}}}"#)).expect("schema")
    };
    let mut schema = compiled(&PackageName::builtin(), &format!(r#""users":{{"fields":{{}},"indexes":[],{NO_RULES}}}"#));
    let body: Vec<String> = collections
        .iter()
        .map(|(name, fields, indexes)| format!(r#""{name}":{{"fields":{{{fields}}},"indexes":[{indexes}],{NO_RULES}}}"#))
        .collect();
    schema.merge(compiled(&package(), &body.join(","))).expect("merge");
    schema.validate().expect("valid");
    schema
}

/// One collection `notes` with these fields and indexes.
fn notes(fields: &str, indexes: &str) -> Schema {
    schema(&[("notes", fields, indexes)])
}

/// A database at the canonical DDL of `schema`, with foreign keys on, and these rows.
fn database(schema: &Schema, rows: &str) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    for name in schema.collections.keys() {
        for statement in create_statements(schema, &name.table()).expect("ddl") {
            conn.execute_batch(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
        }
    }
    conn.execute_batch(rows).unwrap_or_else(|e| panic!("{rows}: {e}"));
    conn
}

/// Runs statements as the runner does, through its own procedure ([`run_statements`]).
fn apply(conn: &Connection, statements: &[String]) -> Result<(), String> {
    let result = run_statements(conn, statements).map_err(|e| {
        let mut text = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(cause) = source {
            text.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        text
    });
    let on: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).expect("pragma");
    assert_eq!(on, 1, "foreign keys read as on after the transaction");
    result
}

/// Each flag is `--name value`; the value may hold spaces.
fn decisions(flags: &[&str]) -> Decisions {
    Decisions::from_args(flags.iter().flat_map(|flag| match flag.split_once(' ') {
        Some((name, value)) => vec![name, value],
        None => vec![*flag],
    }))
    .expect("flags")
}

fn generated(conn: &Connection, schema: &Schema, flags: &[&str]) -> Result<Option<Migration>, GenerateError> {
    generate(&read_shape(conn).expect("read"), schema, &package(), &decisions(flags))
}

fn migration(conn: &Connection, schema: &Schema, flags: &[&str]) -> Migration {
    generated(conn, schema, flags).unwrap_or_else(|e| panic!("{e}")).expect("a migration")
}

/// The flags of each `Needed` of a `NeedsDecision`.
fn needed(conn: &Connection, schema: &Schema, flags: &[&str]) -> Vec<String> {
    match generated(conn, schema, flags) {
        Err(GenerateError::NeedsDecision(needed)) => needed.iter().map(Needed::flag).collect(),
        other => panic!("expected NeedsDecision, got {other:?}"),
    }
}

fn error(conn: &Connection, schema: &Schema, flags: &[&str]) -> String {
    match generated(conn, schema, flags) {
        Err(error @ GenerateError::NeedsDecision(_)) => panic!("expected another error, got {error}"),
        Err(error) => error.to_string(),
        Ok(m) => panic!("expected an error, got {m:?}"),
    }
}

fn assert_expected(name: &str, text: &str) {
    let path = format!("{}/tests/expected/{name}.sql", env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("FERROBASE_BLESS").is_some() {
        std::fs::write(&path, text).expect("write");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    assert_eq!(text, expected, "the generated file differs from {path}");
}

fn assert_shape(conn: &Connection, schema: &Schema) {
    assert_eq!(compare(&read_shape(conn).expect("read"), &wanted_shape(schema).expect("wanted")), []);
}

fn down_statements(m: &Migration) -> &[String] {
    match &m.down {
        Down::Statements(statements) => statements,
        Down::Omitted(reason) => panic!("no down: {reason}"),
    }
}

fn rows(conn: &Connection, sql: &str) -> Vec<Vec<Sql>> {
    let mut statement = conn.prepare(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let count = statement.column_count();
    statement
        .query_map([], |r| (0..count).map(|i| r.get::<_, Sql>(i)).collect::<Result<Vec<_>, _>>())
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Every row of the table by `id`, each as a map from column name to value.
fn table_rows(conn: &Connection, table: &str) -> Vec<BTreeMap<String, Sql>> {
    let select = match table {
        "notes_notes" => r#"SELECT * FROM "notes_notes" ORDER BY id"#,
        "notes_tags" => r#"SELECT * FROM "notes_tags" ORDER BY id"#,
        "notes_links" => r#"SELECT * FROM "notes_links" ORDER BY id"#,
        "users" => r#"SELECT * FROM "users" ORDER BY id"#,
        other => panic!("no static select for {other}"),
    };
    let mut statement = conn.prepare(select).expect("select");
    let names: Vec<String> = statement.column_names().into_iter().map(str::to_string).collect();
    statement
        .query_map([], |r| names.iter().enumerate().map(|(i, name)| Ok((name.clone(), r.get::<_, Sql>(i)?))).collect())
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn text(value: &str) -> Sql {
    Sql::Text(value.to_string())
}

/// The text of the test id of `name`.
fn id(name: &str) -> Sql {
    Sql::Text(test_id(name))
}

/// The fixed case `name`: a database at `old` with `rows`, the migration to `new` with `flags`, its
/// file compared with `tests/expected/<name>.sql`, `parse` of the file, `up` applied and the shape
/// checked, and the generator run again on the result reporting no change.
fn up_case(name: &str, old: &Schema, rows: &str, new: &Schema, flags: &[&str]) -> (Connection, Migration) {
    let conn = database(old, rows);
    let m = migration(&conn, new, flags);
    let file = render(&m);
    assert_eq!(render(&migration(&conn, new, flags)), file, "generate is deterministic");
    assert_expected(name, &file);
    let parsed = parse(&file).expect("parse");
    assert_eq!(parsed.up, m.up);
    assert_eq!(
        parsed.down.as_deref(),
        match &m.down {
            Down::Statements(statements) => Some(statements.as_slice()),
            Down::Omitted(_) => None,
        }
    );
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, new);
    assert!(generated(&conn, new, &[]).expect("again").is_none(), "the generator sees no change after up");
    (conn, m)
}

/// Applies the down of `m` and checks that the shape is `old` again.
fn down_case(conn: &Connection, m: &Migration, old: &Schema) {
    apply(conn, down_statements(m)).expect("down");
    assert_shape(conn, old);
}

const TITLE: &str = r#""title": {"type": "text", "required": true}"#;
macro_rules! users_rows {
    () => {
        "INSERT INTO users (id) VALUES ('07531000000000000000000000'), ('07532000000000000000000000');"
    };
}
const USERS_ROWS: &str = users_rows!();

// ---------------------------------------------------------------------------------------------------
// What it writes.

const EVERY_FIELD: &str = r#"
    "title": {"type": "text", "required": true},
    "count": {"type": "int", "required": false, "default": 0},
    "score": {"type": "real", "required": false},
    "pinned": {"type": "bool", "required": false, "default": false},
    "due": {"type": "date", "required": false},
    "state": {"type": "enum", "values": ["draft", "done"], "required": false, "default": "draft"},
    "data": {"type": "json", "required": false},
    "owner": {"type": "relation", "target": "users", "onDelete": "cascade", "required": true},
    "parent": {"type": "relation", "target": "notes", "onDelete": "setNull", "required": false}"#;

#[test]
fn a_new_table_with_every_field_type() {
    let old = schema(&[]);
    let new = notes(EVERY_FIELD, r#"{"fields": ["owner"], "unique": false}, {"fields": ["owner", "title"], "unique": true}"#);
    let (conn, m) = up_case("new_table", &old, USERS_ROWS, &new, &[]);
    assert_eq!(m.loses_on_up, Vec::<String>::new());
    assert_eq!(m.loses_on_down, ["notes_notes"]);
    conn.execute_batch(
        "INSERT INTO notes_notes (id, title, owner) VALUES ('06E31000000000000000000000', 't', '07531000000000000000000000')",
    )
    .expect("insert");
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT id FROM users ORDER BY id"), [[id("u1")], [id("u2")]]);
}

const NOTE_ROWS: &str =
    "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'a'), ('06E32000000000000000000000', 'b');";

#[test]
fn a_nullable_column_is_added_in_place() {
    let old = notes(TITLE, "");
    let new = notes(&format!(r#"{TITLE}, "due": {{"type": "date", "required": false}}"#), "");
    let (conn, m) = up_case("add_nullable_column", &old, NOTE_ROWS, &new, &[]);
    assert_eq!(
        m.up,
        [
            r#"ALTER TABLE "notes_notes" ADD COLUMN "due" INTEGER CONSTRAINT "ck_notes_notes_due" CHECK ("due" BETWEEN -8640000000000000 AND 8640000000000000);"#
        ]
    );
    assert_eq!(
        rows(&conn, "SELECT id, title, due FROM notes_notes ORDER BY id"),
        [[id("n1"), text("a"), Sql::Null], [id("n2"), text("b"), Sql::Null]]
    );
    assert_eq!(m.loses_on_down, ["notes_notes.due"]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT id, title FROM notes_notes ORDER BY id"), [[id("n1"), text("a")], [id("n2"), text("b")]]);
}

#[test]
fn a_column_with_a_default_is_added_in_place() {
    let old = notes(TITLE, "");
    let new = notes(&format!(r#"{TITLE}, "pinned": {{"type": "bool", "required": false, "default": false}}"#), "");
    let (conn, m) = up_case("add_default_column", &old, NOTE_ROWS, &new, &[]);
    assert_eq!(m.up.len(), 1);
    assert_eq!(rows(&conn, "SELECT pinned FROM notes_notes ORDER BY id"), [[Sql::Integer(0)], [Sql::Integer(0)]]);
    down_case(&conn, &m, &old);
}

const TITLE_AND_DUE: &str = r#""title": {"type": "text", "required": true}, "due": {"type": "date", "required": false}"#;

#[test]
fn an_index_is_added_and_another_dropped_in_place() {
    let old = notes(TITLE_AND_DUE, r#"{"fields": ["title"], "unique": false}"#);
    let new = notes(TITLE_AND_DUE, r#"{"fields": ["due", "title"], "unique": false}"#);
    let (conn, m) = up_case("add_and_drop_index", &old, NOTE_ROWS, &new, &[]);
    assert_eq!(
        m.up,
        [r#"DROP INDEX "ix_notes_notes:title";"#, r#"CREATE INDEX "ix_notes_notes:due,title" ON "notes_notes" ("due", "title");"#]
    );
    down_case(&conn, &m, &old);
}

#[test]
fn a_unique_index_is_added_in_place_and_fails_at_run_time_on_duplicates() {
    let old = notes(TITLE, "");
    let new = notes(TITLE, r#"{"fields": ["title"], "unique": true}"#);
    let (conn, m) = up_case("unique_index", &old, NOTE_ROWS, &new, &[]);
    assert_eq!(m.up, [r#"CREATE UNIQUE INDEX "ix_notes_notes:title" ON "notes_notes" ("title");"#]);
    down_case(&conn, &m, &old);
    // Two rows with one title: the migration fails and rolls back.
    conn.execute_batch("UPDATE notes_notes SET title = 'a'").expect("update");
    let error = apply(&conn, &m.up).expect_err("duplicates");
    assert!(error.contains("UNIQUE constraint failed"), "{error}");
    assert_shape(&conn, &old);
}

const COUNT_ROWS: &str = "INSERT INTO notes_notes (id, count) VALUES ('06E31000000000000000000000', 1), ('06E32000000000000000000000', NULL), ('06E33000000000000000000000', 42);";

#[test]
fn a_type_change_rebuilds_the_table_with_a_cast() {
    let old = notes(r#""count": {"type": "int", "required": false}"#, "");
    let new = notes(r#""count": {"type": "text", "required": false}"#, "");
    let (conn, m) = up_case("type_change", &old, COUNT_ROWS, &new, &["--allow-cast notes.count"]);
    assert_eq!(rows(&conn, "SELECT count FROM notes_notes ORDER BY id"), [[text("1")], [Sql::Null], [text("42")]]);
    // text to int can lose values: the down says so.
    assert_eq!(m.loses_on_up, Vec::<String>::new());
    assert_eq!(m.loses_on_down, ["notes_notes.count"]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT count FROM notes_notes ORDER BY id"), [[Sql::Integer(1)], [Sql::Null], [Sql::Integer(42)]]);
}

#[test]
fn a_new_max_bytes_of_a_text_field_rebuilds_the_table_and_copies_the_column() {
    let old = notes(r#""body": {"type": "text", "required": false}"#, "");
    let new = notes(r#""body": {"type": "text", "required": false, "maxBytes": 10}"#, "");
    let conn = database(&old, "INSERT INTO notes_notes (id, body) VALUES ('06E31000000000000000000000', 'ab');");
    let m = migration(&conn, &new, &[]);
    let starting = |start: &str| m.up.iter().filter(|statement| statement.starts_with(start)).collect::<Vec<_>>();
    let (created, copies) = (starting("CREATE TABLE"), starting("INSERT INTO"));
    assert_eq!((created.len(), copies.len()), (1, 1), "{:?}", m.up);
    assert!(created[0].contains(r#"CHECK (octet_length("body") <= 10)"#), "{}", created[0]);
    assert!(copies[0].contains(r#""body""#) && !copies[0].contains("CAST"), "{}", copies[0]);
    assert!(starting("ALTER TABLE").iter().all(|statement| statement.contains("RENAME")), "{:?}", m.up);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(rows(&conn, "SELECT body FROM notes_notes"), [[text("ab")]]);
    // The column with its CHECK is still read as text: taking the limit away needs no decision.
    let back = migration(&conn, &old, &[]);
    apply(&conn, &back.up).expect("the limit taken away");
    assert_shape(&conn, &old);
}

#[test]
fn a_new_text_field_with_max_bytes_is_added_in_place_with_its_check() {
    let old = notes(TITLE, "");
    let new = notes(&format!(r#"{TITLE}, "body": {{"type": "text", "required": false, "maxBytes": 10}}"#), "");
    let conn = database(&old, "");
    let m = migration(&conn, &new, &[]);
    assert_eq!(
        m.up,
        [r#"ALTER TABLE "notes_notes" ADD COLUMN "body" TEXT CONSTRAINT "ck_notes_notes_body" CHECK (octet_length("body") <= 10);"#]
    );
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    down_case(&conn, &m, &old);
}

#[test]
fn a_field_that_becomes_required_is_backfilled() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(TITLE, "");
    let rows_sql = "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'a'), ('06E32000000000000000000000', NULL);";
    let (conn, m) = up_case("required", &old, rows_sql, &new, &[r#"--backfill notes.title="untitled""#]);
    assert_eq!(rows(&conn, "SELECT title FROM notes_notes ORDER BY id"), [[text("a")], [text("untitled")]]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT title FROM notes_notes ORDER BY id"), [[text("a")], [text("untitled")]]);
}

/// A database of part 1b: the canonical DDL of `schema` and `rows`, with `notes_notes` as it was
/// before `_seq` (no column, no index).
fn database_before_seq(schema: &Schema, rows: &str) -> Connection {
    let conn = database(schema, rows);
    conn.execute_batch(r#"DROP INDEX "ix_notes_notes:_seq"; ALTER TABLE "notes_notes" DROP COLUMN "_seq";"#).expect("1b table");
    conn
}

#[test]
fn a_table_without_seq_gets_the_column_and_its_index_in_place_and_a_down_that_removes_them() {
    let schema = notes(TITLE, "");
    let conn = database_before_seq(
        &schema,
        concat!(
            users_rows!(),
            " INSERT INTO notes_notes (id, title, _version) VALUES ('06E31000000000000000000000', 'a', 3), ('06E32000000000000000000000', 'b', 1);"
        ),
    );
    let before = read_shape(&conn).expect("read");
    let m = migration(&conn, &schema, &[]);
    assert_eq!(
        m.up,
        [
            r#"ALTER TABLE "notes_notes" ADD COLUMN "_seq" INTEGER NOT NULL DEFAULT 0;"#,
            r#"CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");"#,
        ]
    );
    assert_eq!(m.loses_on_up, Vec::<String>::new());
    assert_eq!(m.loses_on_down, ["notes_notes._seq"]);
    assert_expected("seq_column", &render(&m));
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &schema);
    assert_eq!(
        rows(&conn, "SELECT id, title, _version, _seq FROM notes_notes ORDER BY id"),
        [vec![id("n1"), text("a"), Sql::Integer(3), Sql::Integer(0)], vec![id("n2"), text("b"), Sql::Integer(1), Sql::Integer(0)],]
    );
    assert!(generated(&conn, &schema, &[]).expect("again").is_none());
    apply(&conn, down_statements(&m)).expect("down");
    assert_eq!(compare(&read_shape(&conn).expect("read"), &before), []);
    assert_eq!(
        rows(&conn, "SELECT id, title, _version FROM notes_notes ORDER BY id"),
        [vec![id("n1"), text("a"), Sql::Integer(3)], vec![id("n2"), text("b"), Sql::Integer(1)],]
    );
}

#[test]
fn a_rebuild_copies_seq_and_makes_its_index_again() {
    let old = notes(TITLE, "");
    let new = notes(r#""title": {"type": "text", "required": true, "default": "x"}"#, "");
    let conn = database(
        &old,
        concat!(
            users_rows!(),
            " INSERT INTO notes_notes (id, title, _seq) VALUES ('06E31000000000000000000000', 'a', 7), ('06E32000000000000000000000', 'b', 9);"
        ),
    );
    let m = migration(&conn, &new, &[]);
    assert!(m.up.iter().any(|statement| statement.starts_with(r#"CREATE TABLE "_new_notes_notes""#)), "{:?}", m.up);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    let seqs = || rows(&conn, "SELECT id, _seq FROM notes_notes ORDER BY id");
    assert_eq!(seqs(), [vec![id("n1"), Sql::Integer(7)], vec![id("n2"), Sql::Integer(9)]]);
    let plan: String = conn.query_row("EXPLAIN QUERY PLAN SELECT id FROM notes_notes WHERE _seq > 7", [], |r| r.get(3)).expect("plan");
    assert!(plan.contains("ix_notes_notes:_seq"), "{plan}");
    apply(&conn, down_statements(&m)).expect("down");
    assert_shape(&conn, &old);
    assert_eq!(seqs(), [vec![id("n1"), Sql::Integer(7)], vec![id("n2"), Sql::Integer(9)]]);
}

#[test]
fn a_new_default_rebuilds_the_table() {
    let old = notes(r#""count": {"type": "int", "required": false, "default": 0}"#, "");
    let new = notes(r#""count": {"type": "int", "required": false, "default": 5}"#, "");
    let (conn, m) =
        up_case("default_change", &old, "INSERT INTO notes_notes (id, count) VALUES ('06E31000000000000000000000', 3);", &new, &[]);
    conn.execute_batch("INSERT INTO notes_notes (id) VALUES ('06E32000000000000000000000')").expect("insert");
    assert_eq!(rows(&conn, "SELECT count FROM notes_notes ORDER BY id"), [[Sql::Integer(3)], [Sql::Integer(5)]]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT count FROM notes_notes ORDER BY id"), [[Sql::Integer(3)], [Sql::Integer(5)]]);
}

#[test]
fn a_new_relation_target_rebuilds_the_table() {
    let lists = ("lists", "", "");
    let old =
        schema(&[("notes", r#""owner": {"type": "relation", "target": "users", "onDelete": "restrict", "required": false}"#, ""), lists]);
    let new =
        schema(&[("notes", r#""owner": {"type": "relation", "target": "lists", "onDelete": "restrict", "required": false}"#, ""), lists]);
    let rows_sql = "INSERT INTO users (id) VALUES ('06C31000000000000000000000'); INSERT INTO notes_lists (id) VALUES ('06C31000000000000000000000');
                    INSERT INTO notes_notes (id, owner) VALUES ('06E31000000000000000000000', '06C31000000000000000000000'), ('06E32000000000000000000000', NULL);";
    let (conn, m) = up_case("relation_target", &old, rows_sql, &new, &[]);
    assert_eq!(rows(&conn, "SELECT \"table\" FROM pragma_foreign_key_list('notes_notes')"), [[text("notes_lists")]]);
    assert_eq!(rows(&conn, "SELECT owner FROM notes_notes ORDER BY id"), [[id("l1")], [Sql::Null]]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT owner FROM notes_notes ORDER BY id"), [[id("l1")], [Sql::Null]]);
}

#[test]
fn a_new_delete_action_rebuilds_the_table() {
    let old = notes(r#""owner": {"type": "relation", "target": "users", "onDelete": "cascade", "required": false}"#, "");
    let new = notes(r#""owner": {"type": "relation", "target": "users", "onDelete": "setNull", "required": false}"#, "");
    let rows_sql =
        concat!(users_rows!(), " INSERT INTO notes_notes (id, owner) VALUES ('06E31000000000000000000000', '07531000000000000000000000');");
    let (conn, m) = up_case("delete_action", &old, rows_sql, &new, &[]);
    down_case(&conn, &m, &old);
    // The cascade of the old shape is enforced again.
    conn.execute_batch("DELETE FROM users WHERE id = '07531000000000000000000000'").expect("delete");
    assert_eq!(rows(&conn, "SELECT count(*) FROM notes_notes"), [[Sql::Integer(0)]]);
}

const STATE: &str = r#""state": {"type": "enum", "values": ["draft", "done"], "required": false, "default": "draft"}"#;
const STATE_MORE: &str = r#""state": {"type": "enum", "values": ["draft", "done", "archived"], "required": false, "default": "draft"}"#;

#[test]
fn a_new_enum_value_rebuilds_the_table_and_the_down_fills_the_old_default() {
    let old = notes(STATE, "");
    let new = notes(STATE_MORE, "");
    let (conn, m) =
        up_case("enum_values", &old, "INSERT INTO notes_notes (id, state) VALUES ('06E31000000000000000000000', 'done');", &new, &[]);
    conn.execute_batch("INSERT INTO notes_notes (id, state) VALUES ('06E32000000000000000000000', 'archived')").expect("insert");
    assert_eq!(m.loses_on_down, ["notes_notes.state"]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT state FROM notes_notes ORDER BY id"), [[text("done")], [text("draft")]]);
}

#[test]
fn a_new_enum_value_with_no_default_has_no_down() {
    let old = notes(r#""mood": {"type": "enum", "values": ["a", "b"], "required": false}"#, "");
    let new = notes(r#""mood": {"type": "enum", "values": ["a", "b", "c"], "required": false}"#, "");
    let (_, m) =
        up_case("enum_values_no_down", &old, "INSERT INTO notes_notes (id, mood) VALUES ('06E31000000000000000000000', 'a');", &new, &[]);
    let Down::Omitted(reason) = &m.down else { panic!("a down") };
    assert_eq!(
        reason,
        "the down would remove values of the enum notes.mood, and the field has no default to put in the rows that hold them"
    );
}

#[test]
fn a_dropped_indexed_column_rebuilds_the_table() {
    let old = notes(
        r#""title": {"type": "text", "required": false}, "n": {"type": "int", "required": false}"#,
        r#"{"fields": ["title"], "unique": false}"#,
    );
    let new = notes(r#""n": {"type": "int", "required": false}"#, "");
    let rows_sql = "INSERT INTO notes_notes (id, title, n) VALUES ('06E31000000000000000000000', 'a', 1);";
    let (conn, m) = up_case("drop_indexed_column", &old, rows_sql, &new, &["--allow-drop notes.title"]);
    assert_eq!(m.loses_on_up, ["notes_notes.title"]);
    assert_eq!(rows(&conn, "SELECT id, n FROM notes_notes"), [[id("n1"), Sql::Integer(1)]]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT id, title, n FROM notes_notes"), [[id("n1"), Sql::Null, Sql::Integer(1)]]);
}

#[test]
fn a_dropped_required_column_has_no_down() {
    let old = notes(&format!(r#"{TITLE}, "n": {{"type": "int", "required": false}}"#), "");
    let new = notes(r#""n": {"type": "int", "required": false}"#, "");
    let conn = database(&old, NOTE_ROWS);
    let m = migration(&conn, &new, &["--allow-drop notes.title"]);
    let Down::Omitted(reason) = &m.down else { panic!("a down") };
    assert_eq!(reason, "the down would add the required field notes.title again, and it has no default to put in the existing rows");
}

#[test]
fn equal_shapes_give_no_migration_and_a_decision_for_them_matches_nothing() {
    let old = notes(TITLE, "");
    let conn = database(&old, "");
    assert!(generated(&conn, &old, &[]).expect("generate").is_none());
    assert_eq!(
        error(&conn, &old, &["--allow-cast notes.title"]),
        "--allow-cast notes.title matches nothing: the type of notes.title does not change"
    );
    assert_eq!(
        error(&conn, &old, &["--allow-drop notes.title"]),
        "--allow-drop notes.title matches nothing: the schema still has the field notes.title"
    );
}

#[test]
fn an_int_that_becomes_a_date_is_a_cast_and_a_value_outside_the_date_range_fails_its_check() {
    let int = notes(r#""due": {"type": "int", "required": false}"#, "");
    let date = notes(r#""due": {"type": "date", "required": false}"#, "");
    let conn = database(
        &int,
        "INSERT INTO notes_notes (id, due) VALUES ('06E31000000000000000000000', 1000000000000000), ('06E32000000000000000000000', 9000000000000000);",
    );
    assert_eq!(needed(&conn, &date, &[]), ["--allow-cast notes.due"]);
    let m = migration(&conn, &date, &["--allow-cast notes.due"]);
    assert_eq!(m.loses_on_up, Vec::<String>::new(), "a value is kept, or the migration fails");
    let error = apply(&conn, &m.up).expect_err("9 * 10^15 is not a date");
    assert!(error.contains("CHECK constraint failed: ck_notes_notes_due"), "{error}");
    assert_shape(&conn, &int);
    conn.execute_batch("UPDATE notes_notes SET due = 0 WHERE id = '06E32000000000000000000000'").expect("fix");
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &date);
    assert_eq!(rows(&conn, "SELECT due FROM notes_notes ORDER BY id"), [[Sql::Integer(1_000_000_000_000_000)], [Sql::Integer(0)]]);
    // A date is always an int: the way back keeps every value.
    assert_eq!(needed(&conn, &int, &[]), ["--allow-cast notes.due"]);
    assert_eq!(m.loses_on_down, Vec::<String>::new());
    down_case(&conn, &m, &int);
    assert_eq!(rows(&conn, "SELECT due FROM notes_notes ORDER BY id"), [[Sql::Integer(1_000_000_000_000_000)], [Sql::Integer(0)]]);
}

// ---------------------------------------------------------------------------------------------------
// Changes that need a decision.

#[test]
fn a_gone_field_and_a_new_field_need_a_rename_or_a_drop() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(r#""name": {"type": "text", "required": false}"#, "");
    let conn = database(&old, "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'kept');");
    assert_eq!(needed(&conn, &new, &[]), ["--rename notes.title:notes.name or --allow-drop notes.title"]);
    let Err(GenerateError::NeedsDecision(list)) = generated(&conn, &new, &[]) else { panic!("needs") };
    let explanations: Vec<&str> = list[0].alternatives.iter().map(|a| a.explanation.as_str()).collect();
    assert_eq!(
        explanations,
        ["the field notes.title is now called notes.name, and its values are kept", "the field notes.title is removed with its values"]
    );
    // A field of another type is not offered as a rename.
    let other = notes(r#""name": {"type": "int", "required": false}"#, "");
    assert_eq!(needed(&conn, &other, &[]), ["--allow-drop notes.title"]);
}

#[test]
fn a_rename_keeps_the_values() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, r#"{"fields": ["title"], "unique": false}"#);
    let new = notes(r#""name": {"type": "text", "required": false}"#, r#"{"fields": ["name"], "unique": false}"#);
    let rows_sql =
        "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'kept'), ('06E32000000000000000000000', NULL);";
    let (conn, m) = up_case("rename_field", &old, rows_sql, &new, &["--rename notes.title:notes.name"]);
    assert_eq!(m.loses_on_up, Vec::<String>::new());
    assert_eq!(m.loses_on_down, Vec::<String>::new());
    assert_eq!(rows(&conn, "SELECT id, name FROM notes_notes ORDER BY id"), [[id("n1"), text("kept")], [id("n2"), Sql::Null]]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT id, title FROM notes_notes ORDER BY id"), [[id("n1"), text("kept")], [id("n2"), Sql::Null]]);
}

#[test]
fn a_drop_instead_of_a_rename_loses_the_values() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(r#""name": {"type": "text", "required": false}"#, "");
    let conn = database(&old, "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'gone');");
    let m = migration(&conn, &new, &["--allow-drop notes.title"]);
    assert_eq!(m.loses_on_up, ["notes_notes.title"]);
    apply(&conn, &m.up).expect("up");
    assert_eq!(rows(&conn, "SELECT id, name FROM notes_notes"), [[id("n1"), Sql::Null]]);
}

#[test]
fn a_gone_collection_and_a_new_one_need_a_rename_or_a_drop() {
    let old = notes(TITLE, "");
    let new = schema(&[("memos", TITLE, "")]);
    assert_eq!(needed(&database(&old, ""), &new, &[]), ["--rename notes:memos or --allow-drop notes"]);
}

const TAGS_OF_NOTES: &str = r#""note": {"type": "relation", "target": "notes", "onDelete": "cascade", "required": true}"#;
const TAGS_OF_MEMOS: &str = r#""note": {"type": "relation", "target": "memos", "onDelete": "cascade", "required": true}"#;

#[test]
fn a_renamed_collection_is_rebuilt_and_the_tables_that_reference_it_follow() {
    let old = schema(&[("notes", TITLE, r#"{"fields": ["title"], "unique": true}"#), ("tags", TAGS_OF_NOTES, "")]);
    let new = schema(&[("memos", TITLE, r#"{"fields": ["title"], "unique": true}"#), ("tags", TAGS_OF_MEMOS, "")]);
    let rows_sql = "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'a'), ('06E32000000000000000000000', 'b');
                    INSERT INTO notes_tags (id, note) VALUES ('07431000000000000000000000', '06E31000000000000000000000'), ('07432000000000000000000000', '06E32000000000000000000000');";
    let (conn, m) = up_case("rename_collection", &old, rows_sql, &new, &["--rename notes:memos"]);
    assert_eq!(rows(&conn, "SELECT id, title FROM notes_memos ORDER BY id"), [[id("n1"), text("a")], [id("n2"), text("b")]]);
    assert_eq!(rows(&conn, "SELECT id, note FROM notes_tags ORDER BY id"), [[id("t1"), id("n1")], [id("t2"), id("n2")]]);
    assert_eq!(rows(&conn, "SELECT \"table\" FROM pragma_foreign_key_list('notes_tags')"), [[text("notes_memos")]]);
    // The constraint and index names are those of the new table.
    let sql = rows(&conn, "SELECT group_concat(sql, ' ') FROM sqlite_schema");
    let Sql::Text(sql) = &sql[0][0] else { panic!("sql") };
    assert!(sql.contains("ix_notes_memos:title") && !sql.contains("notes_notes") && !sql.contains("_new_"), "{sql}");
    // The cascade works on the renamed table.
    conn.execute_batch("DELETE FROM notes_memos WHERE id = '06E31000000000000000000000'").expect("delete");
    assert_eq!(rows(&conn, "SELECT id FROM notes_tags"), [[id("t2")]]);
    down_case(&conn, &m, &old);
    assert_eq!(rows(&conn, "SELECT id, note FROM notes_tags ORDER BY id"), [[id("t2"), id("n2")]]);
    assert_eq!(rows(&conn, "SELECT \"table\" FROM pragma_foreign_key_list('notes_tags')"), [[text("notes_notes")]]);
}

#[test]
fn a_rename_of_a_collection_and_of_its_field_together() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = schema(&[("memos", r#""name": {"type": "text", "required": false}"#, "")]);
    let conn = database(&old, "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'kept');");
    let m = migration(&conn, &new, &["--rename notes:memos", "--rename notes.title:memos.name"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(rows(&conn, "SELECT id, name FROM notes_memos"), [[id("n1"), text("kept")]]);
    apply(&conn, down_statements(&m)).expect("down");
    assert_shape(&conn, &old);
    assert_eq!(rows(&conn, "SELECT id, title FROM notes_notes"), [[id("n1"), text("kept")]]);
    assert_eq!(
        error(&conn, &new, &["--rename notes:memos", "--rename notes.title:notes.name"]),
        "--rename notes.title:notes.name matches nothing: the schema has no collection notes; name the new field by the new name of its collection"
    );
}

#[test]
fn a_gone_field_or_collection_needs_allow_drop() {
    let old = schema(&[("notes", &format!(r#"{TITLE}, "n": {{"type": "int", "required": false}}"#), ""), ("tags", "", "")]);
    let new = notes(r#""n": {"type": "int", "required": false}"#, "");
    let conn = database(&old, "");
    assert_eq!(needed(&conn, &new, &[]), ["--allow-drop notes.title", "--allow-drop tags"]);
    let m = migration(&conn, &new, &["--allow-drop notes.title", "--allow-drop tags"]);
    assert_eq!(m.loses_on_up, ["notes_notes.title", "notes_tags"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
}

#[test]
fn a_new_required_field_needs_a_backfill() {
    let old = notes(TITLE, "");
    let new = notes(&format!(r#"{TITLE}, "priority": {{"type": "int", "required": true}}"#), "");
    let conn = database(&old, NOTE_ROWS);
    assert_eq!(needed(&conn, &new, &[]), ["--backfill notes.priority=<value>"]);
    let m = migration(&conn, &new, &["--backfill notes.priority=0"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(rows(&conn, "SELECT priority FROM notes_notes ORDER BY id"), [[Sql::Integer(0)], [Sql::Integer(0)]]);
    apply(&conn, down_statements(&m)).expect("down");
    assert_shape(&conn, &old);
}

#[test]
fn a_field_that_becomes_required_without_a_default_needs_a_backfill() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(TITLE, "");
    assert_eq!(needed(&database(&old, ""), &new, &[]), ["--backfill notes.title=<value>"]);
    // With a default, the rows that hold null get the default.
    let with_default = notes(r#""title": {"type": "text", "required": true, "default": "none"}"#, "");
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', NULL), ('06E32000000000000000000000', 'b');",
    );
    let m = migration(&conn, &with_default, &[]);
    apply(&conn, &m.up).expect("up");
    assert_eq!(rows(&conn, "SELECT title FROM notes_notes ORDER BY id"), [[text("none")], [text("b")]]);
}

#[test]
fn a_type_change_needs_allow_cast_and_a_lossy_one_allow_lossy() {
    let int = notes(r#""count": {"type": "int", "required": false}"#, "");
    let text_field = notes(r#""count": {"type": "text", "required": false}"#, "");
    assert_eq!(needed(&database(&int, ""), &text_field, &[]), ["--allow-cast notes.count"]);
    let conn = database(
        &text_field,
        "INSERT INTO notes_notes (id, count) VALUES ('06E31000000000000000000000', '12'), ('06E32000000000000000000000', 'x');",
    );
    assert_eq!(needed(&conn, &int, &[]), ["--allow-cast notes.count --allow-lossy notes.count"]);
    assert_eq!(needed(&conn, &int, &["--allow-cast notes.count"]), ["--allow-lossy notes.count"]);
    assert_eq!(needed(&conn, &int, &["--allow-lossy notes.count"]), ["--allow-cast notes.count"]);
    let m = migration(&conn, &int, &["--allow-cast notes.count", "--allow-lossy notes.count"]);
    assert_eq!(m.loses_on_up, ["notes_notes.count"]);
    apply(&conn, &m.up).expect("up");
    assert_eq!(rows(&conn, "SELECT count FROM notes_notes ORDER BY id"), [[Sql::Integer(12)], [Sql::Integer(0)]]);
}

#[test]
fn an_enum_that_loses_a_value_needs_a_backfill() {
    let old = notes(r#""state": {"type": "enum", "values": ["draft", "done", "old"], "required": false}"#, "");
    let new = notes(r#""state": {"type": "enum", "values": ["draft", "done"], "required": false}"#, "");
    assert_eq!(needed(&database(&old, ""), &new, &[]), ["--backfill notes.state=<value>"]);
    let rows_sql = "INSERT INTO notes_notes (id, state) VALUES ('06E31000000000000000000000', 'old'), ('06E32000000000000000000000', 'done'), ('06E33000000000000000000000', NULL);";
    let (conn, m) = up_case("enum_loses_value", &old, rows_sql, &new, &["--backfill notes.state=draft"]);
    assert_eq!(rows(&conn, "SELECT state FROM notes_notes ORDER BY id"), [[text("draft")], [text("done")], [Sql::Null]]);
    assert_eq!(m.loses_on_up, ["notes_notes.state"]);
}

// ---------------------------------------------------------------------------------------------------
// Decisions that are wrong.

#[test]
fn a_decision_that_matches_nothing_is_an_error_that_names_it() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(r#""title": {"type": "text", "required": false}, "body": {"type": "text", "required": false}"#, "");
    let conn = database(&old, "");
    assert_eq!(
        error(&conn, &new, &["--rename notes.nope:notes.body"]),
        "--rename notes.nope:notes.body matches nothing: the table notes_notes has no column nope"
    );
    assert_eq!(
        error(&conn, &new, &["--rename notes.title:notes.body"]),
        "--rename notes.title:notes.body matches nothing: the schema still has the field notes.title"
    );
    assert_eq!(
        error(&conn, &new, &["--backfill notes.body=\"x\""]),
        "--backfill notes.body=\"x\" is not needed: no row of notes.body needs a value"
    );
    assert_eq!(
        error(&conn, &new, &["--allow-cast notes.title"]),
        "--allow-cast notes.title matches nothing: the type of notes.title does not change"
    );
    assert_eq!(
        error(&conn, &new, &["--allow-lossy notes.title"]),
        "--allow-lossy notes.title matches nothing: the change of notes.title loses no value"
    );
    assert_eq!(
        error(&conn, &new, &["--allow-drop notes.title"]),
        "--allow-drop notes.title matches nothing: the schema still has the field notes.title"
    );
    assert_eq!(error(&conn, &new, &["--allow-drop memos"]), "--allow-drop memos matches nothing: the database has no table notes_memos");
    assert_eq!(error(&conn, &new, &["--backfill memos.x=1"]), "--backfill memos.x=1 matches nothing: the schema has no field memos.x");
}

#[test]
fn a_rename_whose_target_exists_is_an_error() {
    let old = notes(r#""title": {"type": "text", "required": false}, "body": {"type": "text", "required": false}"#, "");
    let new = notes(r#""body": {"type": "text", "required": false}"#, "");
    assert_eq!(
        error(&database(&old, ""), &new, &["--rename notes.title:notes.body"]),
        "--rename notes.title:notes.body cannot rename to notes.body: the table notes_notes has that column already"
    );
}

#[test]
fn a_rename_across_types_needs_allow_cast() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(r#""name": {"type": "int", "required": false}"#, "");
    let conn = database(&old, "");
    assert_eq!(needed(&conn, &new, &["--rename notes.title:notes.name"]), ["--allow-cast notes.name --allow-lossy notes.name"]);
    let m = migration(&conn, &new, &["--rename notes.title:notes.name", "--allow-cast notes.name", "--allow-lossy notes.name"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
}

#[test]
fn a_backfill_of_the_wrong_type_is_an_error() {
    let old = notes(TITLE, "");
    let new = notes(&format!(r#"{TITLE}, "priority": {{"type": "int", "required": true}}"#), "");
    let conn = database(&old, "");
    assert_eq!(
        error(&conn, &new, &["--backfill notes.priority=\"high\""]),
        "--backfill notes.priority=\"high\" does not fit the field: the value \"high\" is not a value of type int"
    );
    assert_eq!(
        error(&conn, &new, &["--backfill notes.priority=9007199254740992"]),
        "--backfill notes.priority=9007199254740992 does not fit the field: the value 9007199254740992 is not a value of type int"
    );
    let state = notes(&format!(r#"{TITLE}, "state": {{"type": "enum", "values": ["a"], "required": true}}"#), "");
    assert_eq!(
        error(&conn, &state, &["--backfill notes.state=b"]),
        "--backfill notes.state=\"b\" does not fit the field: the value \"b\" is not one of the enum values"
    );
}

/// A new `yjs` field needs no backfill (plan 2d-3 Task 6): the migration gives each row its own document id, and a step
/// after the SQL makes its document row. One backfill value would give every row the same document, so a `--backfill` of
/// it is still an error.
#[test]
fn a_new_yjs_field_needs_no_backfill() {
    let old = notes(TITLE, "");
    let new = notes(&format!(r#"{TITLE}, "body": {{"type": "yjs", "required": true, "protectedKeys": []}}"#), "");
    let conn = database(&old, NOTE_ROWS);
    assert_eq!(
        error(&conn, &new, &["--backfill notes.body=06E31000000000000000000000"]),
        "--backfill notes.body=\"06E31000000000000000000000\" does not fit the field: a yjs field is not backfilled: the migration gives each row its own document"
    );
    // No decision is asked for.
    let m = migration(&conn, &new, &[]);
    assert_eq!(m.files_on_up.iter().map(FileStep::line).collect::<Vec<_>>(), ["-- This step makes the documents of: notes/notes.body"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    let ids: Vec<String> =
        conn.prepare("SELECT body FROM notes_notes").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(ids.len() >= 2 && ids.iter().all(|id| ferrobase_data::is_ulid(id)), "{ids:?}");
    assert_eq!(ids.iter().collect::<std::collections::BTreeSet<_>>().len(), ids.len(), "{ids:?}");
    // The twin, on the old database: a new required text field takes the same backfill.
    let conn = database(&old, NOTE_ROWS);
    let text_field = notes(&format!(r#"{TITLE}, "body": {{"type": "text", "required": true}}"#), "");
    let m = migration(&conn, &text_field, &["--backfill notes.body=06E31000000000000000000000"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &text_field);
}

/// Ruling I3d (Task 6): a type change to or from `yjs` is refused, also with `--allow-cast`: no conversion maps values to
/// document ids or back. The twin: a rename that keeps the type moves the documents, and a drop drops them (I4).
#[test]
fn a_type_change_to_or_from_yjs_is_refused() {
    let yjs = |name: &str| notes(&format!(r#"{TITLE}, "{name}": {{"type": "yjs", "required": true, "protectedKeys": []}}"#), "");
    let text = notes(&format!(r#"{TITLE}, "body": {{"type": "text", "required": false}}"#), "");
    let conn = database(&text, "");
    for flags in [&[][..], &["--allow-cast notes.body", "--allow-lossy notes.body"][..]] {
        assert_eq!(
            error(&conn, &yjs("body"), flags),
            "notes.body changes its type from text to yjs: a field cannot change to or from yjs; drop the field and add it again"
        );
    }
    let conn = database(&yjs("body"), "");
    assert_eq!(
        error(&conn, &text, &["--allow-cast notes.body"]),
        "notes.body changes its type from yjs to text: a field cannot change to or from yjs; drop the field and add it again"
    );
    // The twins: the same type under a new name, and a drop.
    let m = migration(&conn, &yjs("content"), &["--rename notes.body:notes.content"]);
    assert_eq!(
        m.files_on_up.iter().map(FileStep::line).collect::<Vec<_>>(),
        ["-- This step moves the documents of: notes/notes.body to notes/notes.content"]
    );
    assert_eq!(
        m.files_on_down.iter().map(FileStep::line).collect::<Vec<_>>(),
        ["-- This step moves the documents of: notes/notes.content to notes/notes.body"]
    );
    let none = notes(TITLE, "");
    let m = migration(&conn, &none, &["--allow-drop notes.body"]);
    assert_eq!(m.files_on_up.iter().map(FileStep::line).collect::<Vec<_>>(), ["-- This step drops the documents of: notes/notes.body"]);
    // The down adds the field again with a new document for each row.
    assert_eq!(m.files_on_down.iter().map(FileStep::line).collect::<Vec<_>>(), ["-- This step makes the documents of: notes/notes.body"]);
    let file = render(&m);
    let down_part = &file[file.find("-- down\n").expect("down")..];
    assert!(down_part.contains("-- In this step each row gets a new, empty document: notes/notes.body\n"), "{file}");
    assert!(!file[..file.len() - down_part.len()].contains("new, empty document"), "{file}");
    assert_eq!(parse(&file).expect("parse").down_files, m.files_on_down, "the comment is no step");
}

#[test]
fn two_decisions_for_one_path_are_an_error() {
    let old = notes(r#""title": {"type": "text", "required": false}"#, "");
    let new = notes(r#""name": {"type": "text", "required": false}"#, "");
    assert_eq!(
        error(&database(&old, ""), &new, &["--rename notes.title:notes.name", "--allow-drop notes.title"]),
        "notes.title has two decisions: --rename notes.title:notes.name and --allow-drop notes.title"
    );
}

#[test]
fn flags_parse_and_refuse_bad_text() {
    let parse = |args: &[&str]| Decisions::from_args(args.iter().copied()).map_err(|e| e.to_string());
    let d = parse(&[
        "--rename",
        "notes.title:notes.name",
        "--allow-drop=notes",
        "--backfill",
        "notes.n=[1,\"a\"]",
        "--allow-cast",
        "a.b",
        "--allow-lossy",
        "a.b",
    ])
    .expect("parse");
    assert_eq!(d.renames.len(), 1);
    assert_eq!(d.allow_drop.iter().map(ToString::to_string).collect::<Vec<_>>(), ["notes"]);
    assert_eq!(d.backfill.keys().map(ToString::to_string).collect::<Vec<_>>(), ["notes.n"]);
    assert_eq!(parse(&["--frobnicate", "x"]).expect_err("unknown"), "unknown decision flag --frobnicate");
    assert_eq!(parse(&["--rename"]).expect_err("value"), "--rename needs a value");
    assert_eq!(parse(&["--rename", "a.b"]).expect_err("colon"), "--rename a.b: write --rename old:new");
    assert_eq!(
        parse(&["--rename", "a.b:c"]).expect_err("mixed"),
        "--rename a.b:c: rename a field to a field or a collection to a collection"
    );
    assert_eq!(
        parse(&["--backfill", "a=1"]).expect_err("collection"),
        "--backfill a=1: a backfill fills a field: write collection.field=value"
    );
    assert_eq!(parse(&["--allow-cast", "a"]).expect_err("field"), "--allow-cast a: name a field: collection.field");
    assert_eq!(parse(&["--allow-drop", "a.b.c"]).expect_err("path"), "--allow-drop a.b.c: a path is collection or collection.field");
    assert_eq!(parse(&["--allow-drop", "a", "--allow-drop", "a"]).expect_err("twice"), "--allow-drop a is given twice");
    assert_eq!(parse(&["--backfill", "a.b=1", "--backfill", "a.b=2"]).expect_err("twice"), "--backfill a.b=2 is given twice");
}

/// A backfill value with a token key of serde_json is refused: a parse would read it as other JSON, and as plain text
/// it would fill a json field with a string that nobody asked for. The twin: the token as a string value is a value.
#[test]
fn a_backfill_with_a_token_key_is_refused() {
    let parse = |value: &str| Decisions::from_args(["--backfill", &format!("a.b={value}")]).map_err(|e| e.to_string());
    for marker in ["$serde_json::private::Number", "$serde_json::private::RawValue"] {
        let value = format!(r#"{{"{marker}":"1"}}"#);
        assert_eq!(parse(&value).expect_err(marker), format!("--backfill a.b={value}: the value has a key that is reserved"), "{marker}");
        parse(&format!(r#"["{marker}"]"#)).expect("the token as a value");
    }
}

#[test]
fn a_view_or_a_trigger_is_refused() {
    let old = notes(TITLE, "");
    let conn = database(&old, "CREATE TRIGGER notes_touch AFTER INSERT ON notes_notes BEGIN SELECT 1; END;");
    let new = notes(&format!(r#"{TITLE}, "n": {{"type": "int", "required": false}}"#), "");
    assert_eq!(
        error(&conn, &new, &[]),
        "the database has the trigger notes_touch on notes_notes, which the schema does not declare; the generator never drops what it did not make: remove it with a hand-written migration"
    );
}

#[test]
fn a_table_with_a_clause_that_the_generator_does_not_write_has_no_down() {
    let old = notes(TITLE, "");
    let conn = database(&schema(&[]), "");
    conn.execute_batch(
        r#"CREATE TABLE notes_notes ("id" TEXT PRIMARY KEY ON CONFLICT REPLACE NOT NULL, "title" TEXT NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1) STRICT;"#,
    )
    .expect("table");
    let m = migration(&conn, &old, &[]);
    let Down::Omitted(reason) = &m.down else { panic!("a down") };
    assert_eq!(
        reason,
        "the down cannot write the table notes_notes as it was: the column id has ON CONFLICT REPLACE on its primary key, which the generator does not write"
    );
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &old);
}

// ---------------------------------------------------------------------------------------------------
// The data that a rebuild keeps (review focus 2), and literals that look like SQL (review focus 4).

const NOTES_ALL: &str = r#"
    "title": {"type": "text", "required": false},
    "body": {"type": "text", "required": true},
    "count": {"type": "int", "required": false},
    "score": {"type": "real", "required": false},
    "data": {"type": "json", "required": false},
    "flag": {"type": "bool", "required": false},
    "parent": {"type": "relation", "target": "notes", "onDelete": "setNull", "required": false},
    "state": {"type": "enum", "values": ["a", "b"], "required": false, "default": "a"}"#;
const NOTES_ALL_MORE: &str = r#"
    "title": {"type": "text", "required": false},
    "body": {"type": "text", "required": true},
    "count": {"type": "int", "required": false},
    "score": {"type": "real", "required": false},
    "data": {"type": "json", "required": false},
    "flag": {"type": "bool", "required": false},
    "parent": {"type": "relation", "target": "notes", "onDelete": "setNull", "required": false},
    "state": {"type": "enum", "values": ["a", "b", "c"], "required": false, "default": "a"}"#;
const TAG_FIELDS: &str = r#""note": {"type": "relation", "target": "notes", "onDelete": "cascade", "required": true}"#;
const LINK_FIELDS: &str = r#""note": {"type": "relation", "target": "notes", "onDelete": "setNull", "required": false}"#;

#[test]
fn a_rebuild_keeps_every_row_and_value_of_the_table_and_of_the_tables_that_reference_it() {
    let old =
        schema(&[("notes", NOTES_ALL, r#"{"fields": ["title"], "unique": false}"#), ("tags", TAG_FIELDS, ""), ("links", LINK_FIELDS, "")]);
    let new = schema(&[
        ("notes", NOTES_ALL_MORE, r#"{"fields": ["title"], "unique": false}"#),
        ("tags", TAG_FIELDS, ""),
        ("links", LINK_FIELDS, ""),
    ]);
    let rows_sql = format!(
        "INSERT INTO notes_notes (id, title, body, count, score, data, flag, parent, state) VALUES
            ('06E31000000000000000000000', NULL, '', {max}, 0.1, '{{\"a\":[1,2.5,{{\"b\":null}}],\"c\":\"x''y\"}}', 1, NULL, 'b'),
            ('06E32000000000000000000000', 'it''s \"q\"; -- not a comment /* nor this */', 'line one
line two', {min}, -1e300, 'null', 0, '06E31000000000000000000000', 'a'),
            ('06E33000000000000000000000', 'ünï ☃ 日本', ';', NULL, NULL, NULL, NULL, '06E32000000000000000000000', 'a');
         INSERT INTO notes_tags (id, note) VALUES ('07431000000000000000000000', '06E31000000000000000000000'), ('07432000000000000000000000', '06E32000000000000000000000'), ('07433000000000000000000000', '06E32000000000000000000000');
         INSERT INTO notes_links (id, note) VALUES ('06C31000000000000000000000', '06E31000000000000000000000'), ('06C32000000000000000000000', NULL), ('06C33000000000000000000000', '06E33000000000000000000000');",
        max = ferrobase_data::MAX_INT,
        min = -ferrobase_data::MAX_INT,
    );
    let conn = database(&old, &rows_sql);
    let before: Vec<_> = ["notes_notes", "notes_tags", "notes_links", "users"].iter().map(|t| table_rows(&conn, t)).collect();
    let m = migration(&conn, &new, &[]);
    assert!(m.up.iter().any(|s| s.starts_with("DROP TABLE \"notes_notes\"")), "a rebuild: {:?}", m.up);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    let after: Vec<_> = ["notes_notes", "notes_tags", "notes_links", "users"].iter().map(|t| table_rows(&conn, t)).collect();
    assert_eq!(after, before, "up keeps every row");
    // The children and the self-reference point to the rebuilt table, not to a temporary name.
    for table in ["notes_tags", "notes_links", "notes_notes"] {
        let targets: Vec<String> = conn
            .prepare("SELECT \"table\" FROM pragma_foreign_key_list(?1)")
            .expect("prepare")
            .query_map([table], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(targets, ["notes_notes"], "{table}");
    }
    let sql = rows(&conn, "SELECT group_concat(sql, ' ') FROM sqlite_schema");
    let Sql::Text(sql) = &sql[0][0] else { panic!("sql") };
    assert!(!sql.contains("_new_"), "no temporary name is left: {sql}");
    assert!(sql.contains("\"ck_notes_notes_state\""), "the constraint has its final name: {sql}");
    apply(&conn, down_statements(&m)).expect("down");
    assert_shape(&conn, &old);
    let after_down: Vec<_> = ["notes_notes", "notes_tags", "notes_links", "users"].iter().map(|t| table_rows(&conn, t)).collect();
    assert_eq!(after_down, before, "down keeps every row");
    // The foreign keys are enforced on the rebuilt table: a cascade, a set null and the self-reference.
    conn.execute_batch("DELETE FROM notes_notes WHERE id = '06E31000000000000000000000'").expect("delete");
    assert_eq!(rows(&conn, "SELECT id FROM notes_tags ORDER BY id"), [[id("t2")], [id("t3")]]);
    assert_eq!(
        rows(&conn, "SELECT id, note FROM notes_links ORDER BY id"),
        [[id("l1"), Sql::Null], [id("l2"), Sql::Null], [id("l3"), id("n3")]]
    );
    assert_eq!(rows(&conn, "SELECT parent FROM notes_notes WHERE id = '06E32000000000000000000000'"), [[Sql::Null]]);
    assert!(
        conn.execute_batch("INSERT INTO notes_tags (id, note) VALUES ('07439000000000000000000000', '06D697373696E6700000000000')")
            .is_err()
    );
}

const EVIL: &str = "'); DROP TABLE users; --";

#[test]
fn a_default_an_enum_value_and_a_backfill_that_look_like_sql_are_stored_exactly() {
    let quoted = serde_json::to_string(EVIL).expect("json");
    let fields = format!(
        r#""label": {{"type": "text", "required": false, "default": {quoted}}},
           "state": {{"type": "enum", "values": [{quoted}, "ok"], "required": false, "default": {quoted}}}"#
    );
    let first = notes(&fields, "");
    let conn = database(&schema(&[]), USERS_ROWS);
    let m = migration(&conn, &first, &[]);
    assert_eq!(parse(&render(&m)).expect("parse").up, m.up, "the file splits into the same statements");
    apply(&conn, &m.up).expect("create");
    assert_shape(&conn, &first);
    conn.execute_batch("INSERT INTO notes_notes (id) VALUES ('06E31000000000000000000000')").expect("defaults");
    assert_eq!(rows(&conn, "SELECT label, state FROM notes_notes"), [[text(EVIL), text(EVIL)]]);
    assert!(
        conn.execute_batch("INSERT INTO notes_notes (id, state) VALUES ('06E32000000000000000000000', 'other')").is_err(),
        "the enum check holds"
    );
    let second = notes(&format!(r#"{fields}, "note": {{"type": "text", "required": true}}"#), "");
    let m = migration(&conn, &second, &[&format!("--backfill notes.note={quoted}")]);
    assert_eq!(parse(&render(&m)).expect("parse").up, m.up);
    apply(&conn, &m.up).expect("backfill");
    assert_shape(&conn, &second);
    assert_eq!(rows(&conn, "SELECT label, state, note FROM notes_notes"), [[text(EVIL), text(EVIL), text(EVIL)]]);
    assert_eq!(rows(&conn, "SELECT id FROM users ORDER BY id"), [[id("u1")], [id("u2")]], "no other table is touched");
}

// ---------------------------------------------------------------------------------------------------
// The facts about SQLite that the rebuild relies on.

#[test]
fn a_rebuild_of_a_table_with_a_relation_to_itself_keeps_the_reference() {
    let old = notes(
        r#""parent": {"type": "relation", "target": "notes", "onDelete": "cascade", "required": false}, "n": {"type": "int", "required": false}"#,
        "",
    );
    let new = notes(
        r#""parent": {"type": "relation", "target": "notes", "onDelete": "cascade", "required": false}, "n": {"type": "text", "required": false}"#,
        "",
    );
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, parent) VALUES ('06100000000000000000000000', NULL), ('06200000000000000000000000', '06100000000000000000000000');",
    );
    let m = migration(&conn, &new, &["--allow-cast notes.n"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(rows(&conn, "SELECT \"table\" FROM pragma_foreign_key_list('notes_notes')"), [[text("notes_notes")]]);
    conn.execute_batch("DELETE FROM notes_notes WHERE id = '06100000000000000000000000'").expect("delete");
    assert_eq!(rows(&conn, "SELECT count(*) FROM notes_notes"), [[Sql::Integer(0)]], "the cascade reaches the child row");
}

#[test]
fn a_failed_rebuild_rolls_back_and_leaves_no_temporary_table_so_it_can_run_again() {
    let old = notes(r#""title": {"type": "text", "required": false}, "n": {"type": "int", "required": false, "default": 0}"#, "");
    let new = notes(
        r#""title": {"type": "text", "required": false}, "n": {"type": "int", "required": false, "default": 1}"#,
        r#"{"fields": ["title"], "unique": true}"#,
    );
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'same'), ('06E32000000000000000000000', 'same');",
    );
    let m = migration(&conn, &new, &[]);
    assert!(m.up.iter().any(|s| s.contains("\"_new_notes_notes\"")), "{:?}", m.up);
    apply(&conn, &m.up).expect_err("the unique index fails");
    assert_eq!(rows(&conn, "SELECT count(*) FROM sqlite_schema WHERE name LIKE '%new%'"), [[Sql::Integer(0)]]);
    assert_shape(&conn, &old);
    conn.execute_batch("UPDATE notes_notes SET title = 'other' WHERE id = '06E32000000000000000000000'").expect("fix");
    apply(&conn, &m.up).expect("the same migration runs");
    assert_shape(&conn, &new);
}

// ---------------------------------------------------------------------------------------------------
// The casts.

const KINDS: [(&str, &str); 8] = [
    ("text", r#"{"type": "text", "required": false}"#),
    ("int", r#"{"type": "int", "required": false}"#),
    ("date", r#"{"type": "date", "required": false}"#),
    ("real", r#"{"type": "real", "required": false}"#),
    ("bool", r#"{"type": "bool", "required": false}"#),
    ("enum", r#"{"type": "enum", "values": ["a", "b"], "required": false}"#),
    ("json", r#"{"type": "json", "required": false}"#),
    ("relation", r#"{"type": "relation", "target": "users", "onDelete": "restrict", "required": false}"#),
];

/// The rows of a field of each kind, as SQL literals.
fn samples(kind: &str) -> Vec<Sql> {
    use Sql::{Integer as I, Null as N, Real as R};
    match kind {
        "text" => vec![text("abc"), text("12"), text(""), text("b"), N],
        // Inside the date range, so that int to date keeps every value (a test below takes one outside).
        "int" => vec![I(0), I(1), I(42), I(-8_640_000_000_000_000), N],
        "date" => vec![I(0), I(1), I(-8_640_000_000_000_000), I(8_640_000_000_000_000), N],
        "real" => vec![R(0.5), R(1.000_000_000_000_000_2), R(-2.0), N],
        "bool" => vec![I(0), I(1), N],
        "enum" => vec![text("a"), text("b"), N],
        "json" => vec![text("{\"a\":1}"), text("\"s\""), text("3"), N],
        // The name "é": its test id is `0C3A9…`, text that a cast to a number reads as 0, as it read the
        // old id `u1`; the test id of `u1` starts with digits and casts to a number past the int range.
        _ => vec![text("0C3A9000000000000000000000"), N],
    }
}

/// Whether the cast from one kind to another can lose a value, and the values that it gives for the samples.
fn cast(from: &str, to: &str) -> (bool, Vec<Sql>) {
    use Sql::{Integer as I, Null as N, Real as R};
    let t = |values: &[&str]| values.iter().map(|v| text(v)).collect::<Vec<_>>();
    let with_null = |mut values: Vec<Sql>| {
        values.push(N);
        values
    };
    let (lossy, values) = match (from, to) {
        ("text", "int") => (true, vec![I(0), I(12), I(0), I(0)]),
        ("text", "real") => (true, vec![R(0.0), R(12.0), R(0.0), R(0.0)]),
        ("text", "bool") => (true, vec![I(0), I(1), I(0), I(0)]),
        ("text", "enum") => (false, t(&["a", "a", "a", "b"])),
        ("text", "json") => (false, t(&["\"abc\"", "\"12\"", "\"\"", "\"b\""])),
        ("text", "relation") => (false, t(&["abc", "12", "", "b"])),
        ("text", "date") => (true, vec![I(0), I(12), I(0), I(0)]),
        ("int", "text" | "json" | "relation") => (false, t(&["0", "1", "42", "-8640000000000000"])),
        ("int", "date") => (false, vec![I(0), I(1), I(42), I(-8_640_000_000_000_000)]),
        ("int", "real") => (true, vec![R(0.0), R(1.0), R(42.0), R(-8.64e15)]),
        ("int", "bool") => (true, vec![I(0), I(1), I(1), I(1)]),
        ("int", "enum") => (false, t(&["a", "a", "a", "a"])),
        ("date", "text" | "json" | "relation") => (false, t(&["0", "1", "-8640000000000000", "8640000000000000"])),
        ("date", "int") => (false, vec![I(0), I(1), I(-8_640_000_000_000_000), I(8_640_000_000_000_000)]),
        ("date", "real") => (false, vec![R(0.0), R(1.0), R(-8.64e15), R(8.64e15)]),
        ("date", "bool") => (true, vec![I(0), I(1), I(1), I(1)]),
        ("date", "enum") => (false, t(&["a", "a", "a", "a"])),
        ("real", "text") => (true, t(&["0.5", "1.0", "-2.0"])),
        ("real", "int" | "date") => (true, vec![I(0), I(1), I(-2)]),
        ("real", "bool") => (true, vec![I(1), I(1), I(1)]),
        ("real", "enum") => (true, t(&["a", "a", "a"])),
        ("real", "json") => (true, t(&["0.5", "1.0", "-2.0"])),
        ("real", "relation") => (true, t(&["0.5", "1.0", "-2.0"])),
        ("bool", "text") => (false, t(&["0", "1"])),
        ("bool", "int" | "date") => (false, vec![I(0), I(1)]),
        ("bool", "real") => (false, vec![R(0.0), R(1.0)]),
        ("bool", "enum") => (false, t(&["a", "a"])),
        ("bool", "json") => (false, t(&["0", "1"])),
        ("bool", "relation") => (false, t(&["0", "1"])),
        ("enum", "text") => (false, t(&["a", "b"])),
        ("enum", "int" | "date") => (true, vec![I(0), I(0)]),
        ("enum", "real") => (true, vec![R(0.0), R(0.0)]),
        ("enum", "bool") => (true, vec![I(0), I(0)]),
        ("enum", "json") => (false, t(&["\"a\"", "\"b\""])),
        ("enum", "relation") => (false, t(&["a", "b"])),
        ("json", "text") => (false, t(&["{\"a\":1}", "\"s\"", "3"])),
        ("json", "int" | "date") => (true, vec![I(0), I(0), I(3)]),
        ("json", "real") => (true, vec![R(0.0), R(0.0), R(3.0)]),
        ("json", "bool") => (true, vec![I(0), I(0), I(1)]),
        ("json", "enum") => (false, t(&["a", "a", "a"])),
        ("json", "relation") => (false, t(&["{\"a\":1}", "\"s\"", "3"])),
        ("relation", "text") => (false, vec![id("é")]),
        ("relation", "int" | "date") => (true, vec![I(0)]),
        ("relation", "real") => (true, vec![R(0.0)]),
        ("relation", "bool") => (true, vec![I(0)]),
        ("relation", "enum") => (false, t(&["a"])),
        ("relation", "json") => (false, vec![Sql::Text(format!("\"{}\"", test_id("é")))]),
        other => panic!("no cell {other:?}"),
    };
    (lossy, with_null(values))
}

#[test]
fn every_cast_between_field_kinds_gives_the_values_of_the_matrix() {
    for (from, from_field) in KINDS {
        for (to, to_field) in KINDS {
            if from == to {
                continue;
            }
            let cell = format!("{from} to {to}");
            let (lossy, expected) = cast(from, to);
            let old = notes(&format!(r#""v": {from_field}"#), "");
            let new = notes(&format!(r#""v": {to_field}"#), "");
            let conn = database(&old, "INSERT INTO users (id) VALUES ('0C3A9000000000000000000000');");
            for (i, value) in samples(from).iter().enumerate() {
                conn.execute("INSERT INTO notes_notes (id, v) VALUES (?1, ?2)", rusqlite::params![test_id(&format!("r{i}")), value])
                    .unwrap_or_else(|e| panic!("{cell}: {e}"));
            }
            let original: Vec<Sql> =
                rows(&conn, "SELECT v FROM notes_notes ORDER BY id").into_iter().map(|mut row| row.remove(0)).collect();
            let mut flags = vec!["--allow-cast notes.v".to_string()];
            if lossy {
                flags.push("--allow-lossy notes.v".into());
            }
            if to == "enum" {
                flags.push("--backfill notes.v=a".into());
            }
            let wanted_flags = flags.iter().map(|flag| flag.replace("=a", "=<value>")).collect::<Vec<_>>().join(" ");
            assert_eq!(needed(&conn, &new, &[]), [wanted_flags], "{cell}");
            if to == "relation" {
                for value in expected.iter().filter_map(|v| if let Sql::Text(t) = v { Some(t) } else { None }) {
                    conn.execute("INSERT OR IGNORE INTO users (id) VALUES (?1)", [value]).expect("user");
                }
            }
            let flag_refs: Vec<&str> = flags.iter().map(String::as_str).collect();
            let m = migration(&conn, &new, &flag_refs);
            assert_eq!(m.loses_on_up.contains(&"notes_notes.v".to_string()), lossy || to == "enum", "{cell}: {:?}", m.loses_on_up);
            apply(&conn, &m.up).unwrap_or_else(|e| panic!("{cell}: {e}"));
            assert_shape(&conn, &new);
            let got: Vec<Sql> = rows(&conn, "SELECT v FROM notes_notes ORDER BY id").into_iter().map(|mut row| row.remove(0)).collect();
            assert_eq!(got, expected, "{cell}");
            // The down casts back: the values after up then down, by the cell's state.
            match (&m.down, back(from, to)) {
                (Down::Omitted(_), Back::NoDown) => {}
                (Down::Statements(statements), Back::FailsForeignKey) => {
                    let error = apply(&conn, statements).expect_err(&cell);
                    assert!(error.contains("foreign_key_check"), "{cell}: {error}");
                }
                (Down::Statements(statements), back) => {
                    apply(&conn, statements).unwrap_or_else(|e| panic!("{cell} down: {e}"));
                    assert_shape(&conn, &old);
                    let got: Vec<Sql> =
                        rows(&conn, "SELECT v FROM notes_notes ORDER BY id").into_iter().map(|mut row| row.remove(0)).collect();
                    match back {
                        Back::Restores => assert_eq!(got, original, "{cell}: the down restores every value"),
                        Back::Values(mut values) => {
                            values.push(Sql::Null);
                            assert_eq!(got, values, "{cell}: the down");
                        }
                        Back::NoDown | Back::FailsForeignKey => unreachable!(),
                    }
                    // A lossy reverse cell is listed, and so is the down of json to text, enum or relation, which
                    // reads text that is valid JSON as JSON.
                    let reads_json = from == "json" && matches!(to, "text" | "enum" | "relation");
                    assert_eq!(m.reads_json_on_down.contains(&"notes_notes.v".to_string()), reads_json, "{cell}");
                    assert_eq!(
                        m.loses_on_down.contains(&"notes_notes.v".to_string()),
                        cast(to, from).0 || reads_json,
                        "{cell}: {:?}",
                        m.loses_on_down
                    );
                }
                (down, back) => panic!("{cell}: {down:?}, expected {back:?}"),
            }
        }
    }
}

/// What the down of a cell gives back for the samples.
#[derive(Debug)]
enum Back {
    /// Every original value.
    Restores,
    /// These values (and null for null).
    Values(Vec<Sql>),
    /// A value that the down writes into a relation is no id: `foreign_key_check` fails.
    FailsForeignKey,
    /// The migration has no down: from an enum with no default.
    NoDown,
}

/// The down of each cell of the cast matrix, from the samples. "Restores" where the down inverts the
/// up exactly for every value; else the values, which differ only where the up (lossy, listed in
/// `loses_on_up`) or the down (lossy reverse cell, listed in `loses_on_down`) changed them.
fn back(from: &str, to: &str) -> Back {
    use Back::{FailsForeignKey, NoDown, Restores, Values};
    use Sql::{Integer as I, Real as R};
    let t = |values: &[&str]| Values(values.iter().map(|v| text(v)).collect());
    match (from, to) {
        ("enum", _) => NoDown,
        ("text", "int" | "date") => t(&["0", "12", "0", "0"]),
        ("text", "real") => t(&["0.0", "12.0", "0.0", "0.0"]),
        ("text", "bool") => t(&["0", "1", "0", "0"]),
        ("text", "enum") => t(&["a", "a", "a", "b"]),
        ("int" | "date", "bool") => Values(vec![I(0), I(1), I(1), I(1)]),
        ("date", "enum") => Values(vec![I(0), I(0), I(0), I(0)]),
        ("int", "enum") => Values(vec![I(0), I(0), I(0), I(0)]),
        ("real", "text" | "json" | "relation") => Values(vec![R(0.5), R(1.0), R(-2.0)]),
        ("real", "int" | "date") => Values(vec![R(0.0), R(1.0), R(-2.0)]),
        ("real", "bool") => Values(vec![R(1.0), R(1.0), R(1.0)]),
        ("real", "enum") => Values(vec![R(0.0), R(0.0), R(0.0)]),
        ("bool", "enum") => Values(vec![I(0), I(0)]),
        ("json", "int" | "date") => t(&["0", "0", "3"]),
        ("json", "real") => t(&["0.0", "0.0", "3.0"]),
        ("json", "bool") => t(&["0", "0", "1"]),
        ("json", "enum") => t(&["\"a\"", "\"a\"", "\"a\""]),
        ("relation", "int" | "date" | "real" | "bool" | "enum") => FailsForeignKey,
        _ => Restores,
    }
}

// ---------------------------------------------------------------------------------------------------
// Defects found by the property test (`tests/generate_property.rs`), each as its smallest case.

#[test]
fn a_nullable_text_that_becomes_a_required_enum_asks_for_one_backfill() {
    let old = notes(r#""state": {"type": "text", "required": false}"#, "");
    let new = notes(r#""state": {"type": "enum", "values": ["a", "b"], "required": true}"#, "");
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, state) VALUES ('06E31000000000000000000000', 'a'), ('06E32000000000000000000000', NULL), ('06E33000000000000000000000', 'x');",
    );
    assert_eq!(needed(&conn, &new, &[]), ["--allow-cast notes.state --backfill notes.state=<value>"]);
    let m = migration(&conn, &new, &["--allow-cast notes.state", "--backfill notes.state=b"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(rows(&conn, "SELECT state FROM notes_notes ORDER BY id"), [[text("a")], [text("b")], [text("b")]]);
}

#[test]
fn the_down_of_text_to_json_gives_the_text_back() {
    let old = notes(r#""v": {"type": "text", "required": false}"#, "");
    let new = notes(r#""v": {"type": "json", "required": false}"#, "");
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, v) VALUES ('06E31000000000000000000000', 'abc'), ('06E32000000000000000000000', 'it''s \"q\" é'), ('06E33000000000000000000000', '12'), ('06E34000000000000000000000', NULL);",
    );
    let m = migration(&conn, &new, &["--allow-cast notes.v"]);
    apply(&conn, &m.up).expect("up");
    assert_eq!(rows(&conn, "SELECT v FROM notes_notes ORDER BY id")[0], [text("\"abc\"")]);
    // A JSON value that is not a string, written after up, keeps its text.
    conn.execute_batch("INSERT INTO notes_notes (id, v) VALUES ('06E35000000000000000000000', '[1, 2]')").expect("insert");
    apply(&conn, down_statements(&m)).expect("down");
    assert_shape(&conn, &old);
    assert_eq!(
        rows(&conn, "SELECT v FROM notes_notes ORDER BY id"),
        [[text("abc")], [text("it's \"q\" é")], [text("12")], [Sql::Null], [text("[1, 2]")]]
    );
    assert_eq!(m.loses_on_down, Vec::<String>::new());
}

#[test]
fn the_down_of_relation_to_json_gives_the_ids_back() {
    let old = notes(r#""owner": {"type": "relation", "target": "users", "onDelete": "restrict", "required": false}"#, "");
    let new = notes(r#""owner": {"type": "json", "required": false}"#, "");
    let conn = database(
        &old,
        concat!(
            users_rows!(),
            " INSERT INTO notes_notes (id, owner) VALUES ('06E31000000000000000000000', '07531000000000000000000000'),('06E32000000000000000000000', NULL);"
        ),
    );
    let m = migration(&conn, &new, &["--allow-cast notes.owner"]);
    apply(&conn, &m.up).expect("up");
    apply(&conn, down_statements(&m)).expect("down passes foreign_key_check");
    assert_eq!(rows(&conn, "SELECT owner FROM notes_notes ORDER BY id"), [[id("u1")], [Sql::Null]]);
}

#[test]
fn the_down_of_an_enum_with_a_default_to_json_keeps_the_values() {
    let old = notes(r#""state": {"type": "enum", "values": ["a", "b"], "required": false, "default": "a"}"#, "");
    let new = notes(r#""state": {"type": "json", "required": false}"#, "");
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, state) VALUES ('06E31000000000000000000000', 'a'), ('06E32000000000000000000000', 'b');",
    );
    let m = migration(&conn, &new, &["--allow-cast notes.state"]);
    apply(&conn, &m.up).expect("up");
    apply(&conn, down_statements(&m)).expect("down");
    assert_eq!(rows(&conn, "SELECT state FROM notes_notes ORDER BY id"), [[text("a")], [text("b")]]);
}

#[test]
fn the_down_of_json_to_text_gives_the_json_text_back() {
    let old = notes(r#""v": {"type": "json", "required": false}"#, "");
    let new = notes(r#""v": {"type": "text", "required": false}"#, "");
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, v) VALUES ('06E31000000000000000000000', '{\"a\": 1}'), ('06E32000000000000000000000', '\"s\"'), ('06E33000000000000000000000', NULL);",
    );
    let m = migration(&conn, &new, &["--allow-cast notes.v"]);
    apply(&conn, &m.up).expect("up");
    // Text that is not JSON, written after up, becomes a JSON string.
    conn.execute_batch("INSERT INTO notes_notes (id, v) VALUES ('06E34000000000000000000000', 'abc')").expect("insert");
    apply(&conn, down_statements(&m)).expect("down");
    assert_eq!(
        rows(&conn, "SELECT v FROM notes_notes ORDER BY id"),
        [[text("{\"a\": 1}")], [text("\"s\"")], [Sql::Null], [text("\"abc\"")]]
    );
    // Text written after up that is valid JSON reads back as JSON, not as a string: listed as lost.
    assert_eq!(m.loses_on_down, ["notes_notes.v"]);
    assert_eq!(m.reads_json_on_down, ["notes_notes.v"]);
    let file = render(&m);
    let down_part = &file[file.find("-- down\n").expect("down")..];
    assert!(down_part.contains("-- This step loses the data of: notes_notes.v\n"), "{file}");
    assert!(down_part.contains("-- This step reads text that is valid JSON as JSON, not as a string: notes_notes.v\n"), "{file}");
}

/// The case of the review: text stored after the up of json to text, enum or relation that is valid
/// JSON becomes that JSON value in the down, not a JSON string.
#[test]
fn the_down_of_json_to_text_reads_text_that_is_valid_json_as_json() {
    let old = notes(r#""v": {"type": "json", "required": false}"#, "");
    let new = notes(r#""v": {"type": "text", "required": false}"#, "");
    let conn = database(&old, "");
    let m = migration(&conn, &new, &["--allow-cast notes.v"]);
    apply(&conn, &m.up).expect("up");
    conn.execute_batch(r#"INSERT INTO notes_notes (id, v) VALUES ('06E31000000000000000000000', '123'), ('06E32000000000000000000000', 'null'), ('06E33000000000000000000000', '"q"')"#).expect("insert");
    apply(&conn, down_statements(&m)).expect("down");
    // The number 123, JSON null and the string q: the texts "123", "null" and "\"q\"" are gone.
    let values = rows(&conn, "SELECT json_type(v), v ->> '$' FROM notes_notes ORDER BY id");
    assert_eq!(values, [vec![text("integer"), Sql::Integer(123)], vec![text("null"), Sql::Null], vec![text("text"), text("q")]]);
    let cells = [
        (r#""type": "enum", "values": ["123", "null", "\"q\""]"#, &["--allow-cast notes.v", "--backfill notes.v=\"123\""][..]),
        (r#""type": "relation", "target": "users", "onDelete": "restrict""#, &["--allow-cast notes.v"][..]),
    ];
    for (to, flags) in cells {
        let new = notes(&format!(r#""v": {{{to}, "required": false}}"#), "");
        let conn = database(&old, "");
        let m = migration(&conn, &new, flags);
        assert_eq!(m.loses_on_down, ["notes_notes.v"], "{to}");
        assert_eq!(m.reads_json_on_down, ["notes_notes.v"], "{to}");
    }
}

#[test]
fn a_field_that_becomes_not_null_with_a_default_lists_the_filled_nulls_as_lost_on_up() {
    let old = notes(r#""v": {"type": "text", "required": false}"#, "");
    let new = notes(r#""v": {"type": "text", "required": false, "default": "x"}"#, "");
    let conn =
        database(&old, "INSERT INTO notes_notes (id, v) VALUES ('06E31000000000000000000000', NULL), ('06E32000000000000000000000', 'y');");
    let m = migration(&conn, &new, &[]);
    assert_eq!(m.loses_on_up, ["notes_notes.v"]);
    apply(&conn, &m.up).expect("up");
    assert_eq!(rows(&conn, "SELECT v FROM notes_notes ORDER BY id"), [[text("x")], [text("y")]]);
}

#[test]
fn a_field_that_becomes_required_with_a_backfill_lists_the_filled_nulls_as_lost_on_up() {
    let old = notes(r#""v": {"type": "text", "required": false}"#, "");
    let new = notes(r#""v": {"type": "text", "required": true}"#, "");
    let conn = database(&old, "INSERT INTO notes_notes (id, v) VALUES ('06E31000000000000000000000', NULL);");
    let m = migration(&conn, &new, &["--backfill notes.v=\"z\""]);
    assert_eq!(m.loses_on_up, ["notes_notes.v"]);
}

#[test]
fn a_down_that_makes_a_field_not_null_again_lists_it_as_lost() {
    let old = notes(r#""v": {"type": "text", "required": false, "default": "d"}"#, "");
    let new = notes(r#""v": {"type": "text", "required": false}"#, "");
    let conn = database(&old, "INSERT INTO notes_notes (id, v) VALUES ('06E31000000000000000000000', 'a');");
    let m = migration(&conn, &new, &[]);
    assert_eq!(m.loses_on_down, ["notes_notes.v"]);
    apply(&conn, &m.up).expect("up");
    conn.execute_batch("INSERT INTO notes_notes (id, v) VALUES ('06E32000000000000000000000', NULL)").expect("insert");
    apply(&conn, down_statements(&m)).expect("down");
    assert_eq!(rows(&conn, "SELECT v FROM notes_notes ORDER BY id"), [[text("a")], [text("d")]]);
}

#[test]
fn a_required_field_that_may_be_a_rename_asks_for_its_backfill_only_after_the_drop() {
    let old = notes(TITLE, "");
    let new = notes(r#""name": {"type": "text", "required": true}"#, "");
    let conn = database(&old, NOTE_ROWS);
    // Both decisions printed together could not both be passed: the rename makes the backfill unused.
    assert_eq!(needed(&conn, &new, &[]), ["--rename notes.title:notes.name or --allow-drop notes.title"]);
    assert_eq!(needed(&conn, &new, &["--allow-drop notes.title"]), ["--backfill notes.name=<value>"]);
    let m = migration(&conn, &new, &["--rename notes.title:notes.name"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
}

#[test]
fn index_names_of_fields_and_tables_whose_names_join_to_the_same_text_do_not_collide() {
    // `ix_<table>_<fields>` gave `ix_notes_a_b_c` for all three indexes.
    let new = schema(&[
        (
            "a",
            r#""b_c": {"type": "int", "required": false}, "b": {"type": "int", "required": false}, "c": {"type": "int", "required": false}"#,
            r#"{"fields": ["b_c"], "unique": false}, {"fields": ["b", "c"], "unique": true}"#,
        ),
        ("a_b", r#""c": {"type": "int", "required": false}"#, r#"{"fields": ["c"], "unique": false}"#),
    ]);
    let old = notes("", "");
    let conn = database(&old, "");
    let m = migration(&conn, &new, &["--allow-drop notes"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
}

#[test]
fn a_nullable_field_that_becomes_an_enum_with_a_default_fills_its_nulls_with_the_default() {
    let old = notes(r#""state": {"type": "text", "required": false}"#, "");
    let new = notes(r#""state": {"type": "enum", "values": ["a", "b"], "required": false, "default": "a"}"#, "");
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, state) VALUES ('06E31000000000000000000000', NULL), ('06E32000000000000000000000', 'x'), ('06E33000000000000000000000', 'b');",
    );
    let m = migration(&conn, &new, &["--allow-cast notes.state", "--backfill notes.state=b"]);
    apply(&conn, &m.up).expect("up");
    // The backfill is for the values that the enum does not have; a null gets the default, as for
    // any field that becomes NOT NULL with a default.
    assert_eq!(rows(&conn, "SELECT state FROM notes_notes ORDER BY id"), [[text("a")], [text("b")], [text("b")]]);
}

/// A database made by hand-written DDL: `users` and the table `notes_notes` with this column `v`.
/// The SQL is joined at compile time (`concat!`), so no SQL text is built when the test runs. `$strict` is
/// ` STRICT` or empty.
macro_rules! hand_written {
    ($column:expr, $strict:expr) => {{
        let conn = ferrobase_data::connection::open_in_memory().expect("open");
        conn.execute_batch(concat!(
            "CREATE TABLE users (id TEXT PRIMARY KEY NOT NULL, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0) STRICT;
             CREATE INDEX users_seq ON users (_seq);
             CREATE TABLE notes_notes (id TEXT PRIMARY KEY NOT NULL, ",
            $column,
            ", _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0)",
            $strict,
            ";
             CREATE INDEX notes_seq ON notes_notes (_seq);
             INSERT INTO notes_notes (id) VALUES ('06E31000000000000000000000');"
        ))
        .expect("hand-written tables");
        conn
    }};
}

/// A hand-written column `v` of this type with this literal as its default, migrated to this kind: the down
/// must run, and take the default for a null.
macro_rules! hand_written_default {
    ($sql_type:literal, $kind:literal, $literal:literal) => {{
        let conn = hand_written!(concat!(r#""v" "#, $sql_type, " NOT NULL DEFAULT ", $literal), " STRICT");
        let new = notes(concat!(r#""v": {"type": ""#, $kind, r#"", "required": false}"#), "");
        let m = migration(&conn, &new, &[]);
        apply(&conn, &m.up).expect("up");
        conn.execute_batch("INSERT INTO notes_notes (id) VALUES ('06E32000000000000000000000')").expect("a null");
        apply(&conn, down_statements(&m)).unwrap_or_else(|e| panic!("{}: {e}", $literal));
    }};
}

fn omitted_reason(m: &Migration) -> &str {
    match &m.down {
        Down::Omitted(reason) => reason,
        Down::Statements(statements) => panic!("expected no down, got {statements:?}"),
    }
}

#[test]
fn a_down_does_not_use_a_hand_written_default_that_is_not_one_literal() {
    // `DEFAULT "x"` is the string x in a DEFAULT clause, and the column x inside an expression.
    let conn = hand_written!(r#""v" TEXT NOT NULL DEFAULT "x""#, " STRICT");
    let new = notes(r#""v": {"type": "text", "required": false}"#, "");
    let m = migration(&conn, &new, &[]);
    let reason = omitted_reason(&m);
    assert!(reason.contains("notes.v") && reason.contains("\"x\""), "{reason}");
    // A default that is one literal is used.
    let conn = hand_written!(r#""v" TEXT NOT NULL DEFAULT 'x'"#, " STRICT");
    let m = migration(&conn, &new, &[]);
    assert!(down_statements(&m).iter().any(|s| s.contains("COALESCE(\"v\", 'x')")), "{:?}", m.down);
    hand_written_default!("INTEGER", "int", "-1");
    hand_written_default!("REAL", "real", "+2.5");
    hand_written_default!("INTEGER", "int", "TRUE");
}

#[test]
fn a_down_casts_only_to_a_strict_type_name() {
    let conn = hand_written!(r#""v" VARCHAR(10)"#, "");
    let new = notes(r#""v": {"type": "text", "required": false}"#, "");
    let m = migration(&conn, &new, &["--allow-cast notes.v", "--allow-lossy notes.v"]);
    let reason = omitted_reason(&m);
    assert!(reason.contains("VARCHAR(10)"), "{reason}");
    let conn = hand_written!(r#""v" BLOB"#, " STRICT");
    let m = migration(&conn, &new, &["--allow-cast notes.v", "--allow-lossy notes.v"]);
    assert!(down_statements(&m).iter().any(|s| s.contains("CAST(\"v\" AS BLOB)")), "{:?}", m.down);
}

/// `generate` gives a table to a package only through the schema's collections, so the table of a
/// package whose schema declares no collection is not seen; `generate_part` takes the package's part
/// of the current shape from the caller, and the last collection of a package can be dropped.
#[test]
fn the_last_collection_of_a_package_is_dropped_from_the_part_that_the_caller_gives() {
    let old = notes(r#""title":{"type":"text","required":true}"#, "");
    let conn = database(&old, "INSERT INTO notes_notes (id, title) VALUES ('06E31000000000000000000000', 'a');");
    let empty = schema(&[]);
    assert_eq!(generated(&conn, &empty, &[]).expect("generate"), None, "generate does not see the table");
    let current = read_shape(&conn).expect("read");
    let part = ferrobase_migrate::Shape {
        tables: current.tables.iter().filter(|(name, _)| *name == "notes_notes").map(|(n, t)| (n.clone(), t.clone())).collect(),
        objects: Vec::new(),
    };
    match generate_part(&part, &empty, &package(), &Decisions::default()) {
        Err(GenerateError::NeedsDecision(needed)) => {
            assert_eq!(needed.iter().map(Needed::flag).collect::<Vec<_>>(), ["--allow-drop notes"]);
        }
        other => panic!("expected NeedsDecision, got {other:?}"),
    }
    let m = generate_part(&part, &empty, &package(), &decisions(&["--allow-drop notes"])).expect("generate").expect("a migration");
    assert_eq!(m.up, ["DROP TABLE \"notes_notes\";"]);
    assert_eq!(m.loses_on_up, ["notes_notes"]);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &empty);
}

// ---------------------------------------------------------------------------------------------------
// The table layout of a collection with search: the document key `_doc` (spec section 6.1).

/// `schema` with a search index on these fields of the collection `notes/<collection>`.
fn with_search(mut schema: Schema, collection: &str, fields: &[&str]) -> Schema {
    let name = ferrobase_data::CollectionName::new(&package(), collection).expect("name");
    let entry = schema.collections.get_mut(&name).expect("the collection");
    entry.search = Some(ferrobase_data::SearchIndex {
        fields: fields.iter().map(|field| (*field).to_string()).collect(),
        analyzer: ferrobase_data::Analyzer::Words,
        prefix_index: true,
    });
    schema
}

const TITLE_AND_COUNT: &str = r#""title": {"type": "text", "required": true}, "count": {"type": "text", "required": false}"#;

/// The rows of `notes_notes` by id, as (id, title, count, _version, _seq).
fn note_rows(conn: &Connection) -> Vec<Vec<Sql>> {
    rows(conn, r#"SELECT "id", "title", "count", "_version", "_seq" FROM "notes_notes" ORDER BY "id""#)
}

/// The `_doc` of each row of `notes_notes`, by id.
fn docs(conn: &Connection) -> Vec<Vec<Sql>> {
    rows(conn, r#"SELECT "id", "_doc" FROM "notes_notes" ORDER BY "id""#)
}

/// The `INSERT` of the rebuild of `notes_notes`.
fn rebuild_insert(statements: &[String]) -> &str {
    statements.iter().find(|s| s.starts_with(r#"INSERT INTO "_new_notes_notes""#)).unwrap_or_else(|| panic!("no copy in {statements:?}"))
}

/// Three rows, inserted so that the rowid order (n3, n1, n2) is not the id order.
const THREE_ROWS: &str = r#"
    INSERT INTO notes_notes (id, title, count, _version, _seq) VALUES ('06E33000000000000000000000', 'c', 'z', 4, 7);
    INSERT INTO notes_notes (id, title, count, _version, _seq) VALUES ('06E31000000000000000000000', 'a', NULL, 1, 5);
    INSERT INTO notes_notes (id, title, count, _version, _seq) VALUES ('06E32000000000000000000000', 'b', 'y', 2, 6);"#;

#[test]
fn a_collection_with_search_gets_the_doc_layout() {
    let schema = with_search(notes(TITLE_AND_COUNT, ""), "notes", &["title"]);
    let statements = create_statements(&schema, "notes_notes").expect("ddl");
    // The objects of the search index come last (`generate_search.rs` has their text).
    assert_eq!(statements[2..], ferrobase_migrate::search_statements(&schema, "notes_notes").expect("search statements"));
    assert_eq!(
        statements[..2],
        [
            "CREATE TABLE \"notes_notes\" (\n    \"id\" TEXT NOT NULL UNIQUE,\n    \"count\" TEXT,\n    \"title\" TEXT NOT NULL,\n    \"_version\" INTEGER NOT NULL DEFAULT 1,\n    \"_seq\" INTEGER NOT NULL DEFAULT 0,\n    \"_doc\" INTEGER PRIMARY KEY\n) STRICT;",
            r#"CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");"#,
        ]
    );
    // A collection without search keeps the layout of part 1a.
    assert!(create_statements(&notes(TITLE_AND_COUNT, ""), "notes_notes").expect("ddl")[0].contains(r#""id" TEXT PRIMARY KEY NOT NULL"#));
}

#[test]
fn search_added_rebuilds_into_the_doc_layout_with_no_decision() {
    let old = notes(TITLE_AND_COUNT, "");
    let new = with_search(notes(TITLE_AND_COUNT, ""), "notes", &["title"]);
    let conn = database(&old, THREE_ROWS);
    let before = note_rows(&conn);
    let m = generated(&conn, &new, &[]).unwrap_or_else(|e| panic!("{e}")).expect("a migration");
    assert!(!rebuild_insert(&m.up).contains("_doc"), "{:?}", m.up);
    assert_eq!(m.loses_on_up, Vec::<String>::new());
    assert_eq!(m.loses_on_down, Vec::<String>::new());
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(note_rows(&conn), before);
    // SQLite assigns `_doc` in the order of the copy, which reads the old table in rowid order.
    assert_eq!(docs(&conn), [[id("n1"), Sql::Integer(2)], [id("n2"), Sql::Integer(3)], [id("n3"), Sql::Integer(1)]]);
}

#[test]
fn search_removed_rebuilds_into_the_plain_layout_with_no_decision() {
    let old = with_search(notes(TITLE_AND_COUNT, ""), "notes", &["title"]);
    let new = notes(TITLE_AND_COUNT, "");
    let conn = database(&old, THREE_ROWS);
    let before = note_rows(&conn);
    let m = generated(&conn, &new, &[]).unwrap_or_else(|e| panic!("{e}")).expect("a migration");
    assert!(!rebuild_insert(&m.up).contains("_doc"), "{:?}", m.up);
    assert_eq!(m.loses_on_up, Vec::<String>::new());
    assert_eq!(m.loses_on_down, Vec::<String>::new());
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(note_rows(&conn), before);
}

#[test]
fn a_rebuild_for_another_reason_keeps_each_doc() {
    let old = with_search(notes(TITLE_AND_COUNT, ""), "notes", &["title"]);
    let new = with_search(
        notes(r#""title": {"type": "text", "required": true}, "count": {"type": "int", "required": false}"#, ""),
        "notes",
        &["title"],
    );
    // Nine rows; the rows with `_doc` 2 to 4 and 6 to 8 are deleted, so the rows keep 1, 5 and 9.
    let conn = database(
        &old,
        "INSERT INTO notes_notes (id, title, count) VALUES
            ('06E31000000000000000000000', 't1', '1'), ('06E32000000000000000000000', 't2', '2'), ('06E33000000000000000000000', 't3', '3'),
            ('06E34000000000000000000000', 't4', '4'), ('06E35000000000000000000000', 't5', '5'), ('06E36000000000000000000000', 't6', '6'),
            ('06E37000000000000000000000', 't7', '7'), ('06E38000000000000000000000', 't8', '8'), ('06E39000000000000000000000', 't9', '9');
         DELETE FROM notes_notes WHERE _doc NOT IN (1, 5, 9);",
    );
    assert_eq!(docs(&conn), [[id("n1"), Sql::Integer(1)], [id("n5"), Sql::Integer(5)], [id("n9"), Sql::Integer(9)]]);
    let m = migration(&conn, &new, &["--allow-cast notes.count", "--allow-lossy notes.count"]);
    assert!(rebuild_insert(&m.up).contains(r#""_doc""#), "{:?}", m.up);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(docs(&conn), [[id("n1"), Sql::Integer(1)], [id("n5"), Sql::Integer(5)], [id("n9"), Sql::Integer(9)]]);
    assert_eq!(rows(&conn, "SELECT count FROM notes_notes ORDER BY id"), [[Sql::Integer(1)], [Sql::Integer(5)], [Sql::Integer(9)]]);
}

/// Copy rule 4: `_doc` is never added in place. A table that already has the `id` of the `_doc` layout
/// (`NOT NULL UNIQUE`, as a hand-written migration can leave it) but no `_doc` differs from the wanted table
/// in the missing `_doc` only; `ALTER TABLE ... ADD COLUMN` cannot add a primary key, so the table is rebuilt.
#[test]
fn a_missing_doc_is_never_added_in_place() {
    let new = with_search(notes(TITLE_AND_COUNT, ""), "notes", &["title"]);
    let wanted = create_statements(&new, "notes_notes").expect("ddl");
    let without_doc = wanted[0].replace(",\n    \"_doc\" INTEGER PRIMARY KEY", "");
    assert_ne!(without_doc, wanted[0], "the table text has `_doc`");
    let conn = database(&new, "");
    conn.execute_batch(r#"DROP TABLE "notes_notes";"#).expect("drop");
    for statement in [&without_doc, &wanted[1]] {
        conn.execute_batch(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    conn.execute_batch(THREE_ROWS).expect("rows");
    let before = note_rows(&conn);
    let m = migration(&conn, &new, &[]);
    assert!(!m.up.iter().any(|s| s.contains("ADD COLUMN")), "{:?}", m.up);
    assert!(!rebuild_insert(&m.up).contains("_doc"), "{:?}", m.up);
    apply(&conn, &m.up).expect("up");
    assert_shape(&conn, &new);
    assert_eq!(note_rows(&conn), before);
    assert_eq!(docs(&conn), [[id("n1"), Sql::Integer(2)], [id("n2"), Sql::Integer(3)], [id("n3"), Sql::Integer(1)]]);
}

#[test]
fn a_gone_int_field_is_not_offered_a_rename_to_doc() {
    let old = notes(r#""title": {"type": "text", "required": true}, "n": {"type": "int", "required": false}"#, "");
    let new = with_search(notes(TITLE, ""), "notes", &["title"]);
    let conn = database(&old, "INSERT INTO notes_notes (id, title, n) VALUES ('06E31000000000000000000000', 'a', 1);");
    let needed = match generated(&conn, &new, &[]) {
        Err(GenerateError::NeedsDecision(needed)) => needed,
        other => panic!("expected NeedsDecision, got {other:?}"),
    };
    let flags: Vec<String> = needed.iter().map(Needed::flag).collect();
    assert_eq!(flags, ["--allow-drop notes.n"]);
    let offered: Vec<String> = needed
        .iter()
        .flat_map(|n| &n.alternatives)
        .flat_map(|alternative| &alternative.flags)
        .filter(|flag| flag.ends_with("_doc"))
        .cloned()
        .collect();
    assert_eq!(offered, Vec::<String>::new());
}

#[test]
fn the_down_of_search_added_gives_the_plain_layout_back() {
    let old = notes(TITLE_AND_COUNT, "");
    let new = with_search(notes(TITLE_AND_COUNT, ""), "notes", &["title"]);
    let conn = database(&old, THREE_ROWS);
    let (shape, before) = (read_shape(&conn).expect("read"), table_rows(&conn, "notes_notes"));
    let m = migration(&conn, &new, &[]);
    apply(&conn, &m.up).expect("up");
    apply(&conn, down_statements(&m)).expect("down");
    assert_eq!(read_shape(&conn).expect("read"), shape);
    assert_eq!(table_rows(&conn, "notes_notes"), before);
}

#[test]
fn the_offboard_option_needs_no_migration() {
    let plain = r#""owner": {"type": "relation", "target": "users", "onDelete": "restrict", "required": false}"#;
    let reassign = r#""owner": {"type": "relation", "target": "users", "onDelete": "restrict", "required": false, "offboard": "reassign"}"#;
    let conn = database(&notes(plain, ""), "");
    assert_eq!(generated(&conn, &notes(reassign, ""), &[]).expect("generate"), None, "the option is not a column");
}
