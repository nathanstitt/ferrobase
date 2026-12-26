//! `addable_in_place`: each answer is checked by running the real `ALTER TABLE ADD COLUMN` on a table
//! with a row, with foreign keys on.
use ferrobase_data::{CollectionName, Field, FieldType, OnDelete, PackageName, Value};
use ferrobase_migrate::{addable_in_place, column_definition};

fn users() -> CollectionName {
    CollectionName::new(&PackageName::builtin(), "users").expect("name")
}

/// Every field type with each of: nullable, required with no default, and a default.
fn cases() -> Vec<(String, Field)> {
    let types = [
        (FieldType::Text, Some(Value::Text("x".into()))),
        (FieldType::Int, Some(Value::Int(3))),
        (FieldType::Real, Some(Value::Real(0.5))),
        (FieldType::Bool, Some(Value::Bool(true))),
        (FieldType::Date, Some(Value::Int(0))),
        (FieldType::Enum(vec!["a".into(), "b".into()]), Some(Value::Text("b".into()))),
        (FieldType::Json, Some(Value::Json(serde_json::json!({"a": [1]})))),
        (FieldType::Relation { target: users(), on_delete: OnDelete::Restrict }, None),
        (FieldType::Relation { target: users(), on_delete: OnDelete::Cascade }, None),
        (FieldType::Relation { target: users(), on_delete: OnDelete::SetNull }, None),
    ];
    let mut cases = Vec::new();
    for (index, (field_type, default)) in types.into_iter().enumerate() {
        cases.push((
            format!("f{index}_nullable"),
            Field {
                field_type: field_type.clone(),
                required: false,
                default: None,
                read: None,
                write: None,
                derived: false,
                max_bytes: None,
            },
        ));
        if !matches!(field_type, FieldType::Relation { on_delete: OnDelete::SetNull, .. }) {
            cases.push((
                format!("f{index}_required"),
                Field {
                    field_type: field_type.clone(),
                    required: true,
                    default: None,
                    read: None,
                    write: None,
                    derived: false,
                    max_bytes: None,
                },
            ));
        }
        if let Some(default) = default {
            cases.push((
                format!("f{index}_default"),
                Field {
                    field_type: field_type.clone(),
                    required: false,
                    default: Some(default.clone()),
                    read: None,
                    write: None,
                    derived: false,
                    max_bytes: None,
                },
            ));
            cases.push((
                format!("f{index}_required_default"),
                Field { field_type, required: true, default: Some(default), read: None, write: None, derived: false, max_bytes: None },
            ));
        }
    }
    cases
}

#[test]
fn addable_in_place_says_what_alter_table_add_column_does_on_a_table_with_rows() {
    for (name, field) in cases() {
        let conn = ferrobase_data::connection::open_in_memory().expect("open");
        let on: bool = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).expect("pragma");
        assert!(on, "the bundled SQLite turns foreign keys on");
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY NOT NULL) STRICT; INSERT INTO users VALUES ('u');
             CREATE TABLE t (id TEXT PRIMARY KEY NOT NULL) STRICT; INSERT INTO t VALUES ('r');",
        )
        .expect("create");
        let definition = column_definition("t", &name, &field).expect("definition");
        // Allowed text built from a variable (here and below): `definition` is the output of the DDL generator under
        // test, for each kind of field; the test runs it as the product does.
        let result = conn.execute_batch(&format!("ALTER TABLE t ADD COLUMN {definition}"));
        assert_eq!(result.is_ok(), addable_in_place(&field), "{definition}: {result:?}");
        if result.is_ok() {
            // The existing row has the default, or null.
            let value: rusqlite::types::Value = conn.query_row(&format!("SELECT \"{name}\" FROM t"), [], |r| r.get(0)).expect("select");
            assert_eq!(value == rusqlite::types::Value::Null, field.default.is_none(), "{definition}");
        }
    }
}

/// The largest `int` (JavaScript's `Number.MAX_SAFE_INTEGER`) and the largest `date` (the range of a
/// JavaScript `Date`); the smallest of each is its negative.
const MAX_INT: i64 = 9_007_199_254_740_991;
const MAX_DATE: i64 = 8_640_000_000_000_000;

#[test]
fn a_text_column_with_max_bytes_checks_its_bytes() {
    let field =
        Field { field_type: FieldType::Text, required: false, default: None, read: None, write: None, derived: false, max_bytes: Some(10) };
    let definition = column_definition("demo_notes", "body", &field).expect("definition");
    assert_eq!(definition, r#""body" TEXT CONSTRAINT "ck_demo_notes_body" CHECK (octet_length("body") <= 10)"#);
}

#[test]
fn a_json_column_with_max_bytes_checks_its_bytes_and_stays_json() {
    let field =
        Field { field_type: FieldType::Json, required: false, default: None, read: None, write: None, derived: false, max_bytes: Some(10) };
    let definition = column_definition("demo_notes", "data", &field).expect("definition");
    assert_eq!(definition, r#""data" TEXT CONSTRAINT "ck_demo_notes_data" CHECK (json_valid("data") AND octet_length("data") <= 10)"#);
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch(&format!("CREATE TABLE t (id TEXT PRIMARY KEY NOT NULL, {definition}) STRICT;")).expect("create");
    let insert = |id: &str, value: Option<&str>| conn.execute("INSERT INTO t (id, data) VALUES (?1, ?2)", (id, value));
    insert("bytes", Some(r#"["éééé"]"#)).expect_err("8 characters, 12 bytes");
    insert("at", Some(r#"["éé"]"#)).expect("8 bytes");
    insert("null", None).expect("null");
    insert("long", Some(r#"["123456x"]"#)).expect_err("11 bytes");
    insert("text", Some("{")).expect_err("not json");
}

#[test]
fn an_int_and_a_date_column_check_their_range_and_a_nullable_one_takes_null() {
    for (field_type, max, check) in [
        (FieldType::Int, MAX_INT, r#"CONSTRAINT "ck_t_v" CHECK ("v" BETWEEN -9007199254740991 AND 9007199254740991)"#),
        (FieldType::Date, MAX_DATE, r#"CONSTRAINT "ck_t_v" CHECK ("v" BETWEEN -8640000000000000 AND 8640000000000000)"#),
    ] {
        let field = Field { field_type, required: false, default: None, read: None, write: None, derived: false, max_bytes: None };
        let definition = column_definition("t", "v", &field).expect("definition");
        assert_eq!(definition, format!(r#""v" INTEGER {check}"#));
        let conn = ferrobase_data::connection::open_in_memory().expect("open");
        conn.execute_batch(&format!("CREATE TABLE t (id TEXT PRIMARY KEY NOT NULL, {definition}) STRICT;")).expect("create");
        let insert = |value: Option<i64>| conn.execute("INSERT INTO t (id, v) VALUES (?1, ?2)", (format!("{value:?}"), value));
        for value in [Some(max), Some(-max), Some(0), None] {
            insert(value).unwrap_or_else(|e| panic!("{definition}: {value:?}: {e}"));
        }
        for value in [max + 1, -max - 1, i64::MAX, i64::MIN] {
            let error = insert(Some(value)).expect_err(&format!("{definition}: {value}")).to_string();
            assert!(error.contains("CHECK constraint failed: ck_t_v"), "{error}");
        }
    }
}
