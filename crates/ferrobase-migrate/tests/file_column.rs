//! The column of a `file` field (part 1e-2, plan ruling 4): `TEXT` with the check `length(<column>) = 26`, no
//! foreign key, and read back from the database as the kind `file` (facts B5 and B6).
use ferrobase_data::{PackageName, Schema};
use ferrobase_migrate::{Decisions, GenerateError, Needed, compare, create_statements, generate, read_shape, wanted_shape};
use rusqlite::Connection;

const NO_RULES: &str = r#""rules":{"read":null,"create":null,"update":null,"delete":null}"#;
const FILE: &str = r#""f": {"type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": []}"#;
const FILE_OTHER: &str =
    r#""f": {"type": "file", "required": false, "public": true, "maxBytes": 1000, "types": ["image/*"], "thumbs": ["200x200"]}"#;
const TEXT: &str = r#""f": {"type": "text", "required": false}"#;

fn package() -> PackageName {
    PackageName::parse("notes").expect("package")
}

/// Core `users` and the collection `notes` of the package `notes` with these fields.
fn notes(fields: &str) -> Schema {
    let compiled = |package: &PackageName, body: &str| {
        Schema::from_compiled(package, &format!(r#"{{"formatVersion":7,"collections":{{{body}}}}}"#)).expect("schema")
    };
    let mut schema = compiled(&PackageName::builtin(), &format!(r#""users":{{"fields":{{}},"indexes":[],{NO_RULES}}}"#));
    schema.merge(compiled(&package(), &format!(r#""notes":{{"fields":{{{fields}}},"indexes":[],{NO_RULES}}}"#))).expect("merge");
    schema.validate().expect("valid");
    schema
}

/// A database at the canonical DDL of `schema`.
fn database(schema: &Schema) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    for name in schema.collections.keys() {
        for statement in create_statements(schema, &name.table()).expect("ddl") {
            conn.execute_batch(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
        }
    }
    conn
}

fn flags_needed(conn: &Connection, schema: &Schema) -> Vec<String> {
    let shape = read_shape(conn).expect("read");
    match generate(&shape, schema, &package(), &Decisions::default()) {
        Err(GenerateError::NeedsDecision(needed)) => needed.iter().map(Needed::flag).collect(),
        other => panic!("expected NeedsDecision, got {other:?}"),
    }
}

#[test]
fn a_file_column_is_text_with_a_length_check_and_no_reference() {
    let ddl = create_statements(&notes(FILE), "notes_notes").expect("ddl").join("\n");
    let wanted = r#""f" TEXT CONSTRAINT "ck_notes_notes_f" CHECK (length("f") = 26)"#;
    assert!(ddl.contains(wanted), "{wanted} is not in:\n{ddl}");
    assert!(!ddl.contains("REFERENCES"), "a file column has no foreign key:\n{ddl}");
}

#[test]
fn a_database_made_with_the_column_has_the_wanted_shape() {
    let schema = notes(FILE);
    let conn = database(&schema);
    let shape = read_shape(&conn).expect("read");
    let column = shape.tables["notes_notes"].columns.iter().find(|column| column.name == "f").expect("column f");
    assert_eq!(column.sql_type, "TEXT");
    assert_eq!(column.check.as_ref().map(|check| check.text.as_str()), Some(r#"length("f") = 26"#));
    assert!(column.references.is_none());
    assert_eq!(compare(&read_shape(&conn).expect("read"), &wanted_shape(&schema).expect("wanted")), []);
}

#[test]
fn a_change_between_text_and_file_is_a_change_of_kind() {
    let conn = database(&notes(FILE));
    assert_eq!(flags_needed(&conn, &notes(TEXT)), ["--allow-cast notes.f"]);
    let conn = database(&notes(TEXT));
    assert_eq!(flags_needed(&conn, &notes(FILE)), ["--allow-cast notes.f --allow-lossy notes.f"]);
}

#[test]
fn other_options_of_a_file_field_are_no_change() {
    let conn = database(&notes(FILE));
    let shape = read_shape(&conn).expect("read");
    let migration = generate(&shape, &notes(FILE_OTHER), &package(), &Decisions::default()).expect("generate");
    assert!(migration.is_none(), "{migration:?}");
}

/// Ruling 4: a text value turned into a file id would have no reference, so the new column is null.
#[test]
fn a_change_of_kind_into_file_does_not_copy_the_values() {
    let conn = database(&notes(TEXT));
    conn.execute("INSERT INTO notes_notes (id, f) VALUES ('n1', '01J00000000000000000000000')", []).expect("insert");
    let decisions = Decisions::from_args(["--allow-cast", "notes.f", "--allow-lossy", "notes.f"]).expect("flags");
    let shape = read_shape(&conn).expect("read");
    let migration = generate(&shape, &notes(FILE), &package(), &decisions).expect("generate").expect("a migration");
    for statement in &migration.up {
        conn.execute_batch(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    let stored: Option<String> = conn.query_row("SELECT f FROM notes_notes WHERE id = 'n1'", [], |row| row.get(0)).expect("row");
    assert_eq!(stored, None, "the new file column is null");
    assert_eq!(migration.loses_on_up, ["notes_notes.f"]);
}
