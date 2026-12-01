//! `addable_in_place`: each answer is checked by running the real `ALTER TABLE ADD COLUMN` on a table
//! with a row, with foreign keys on.
use ferrobase_data::{CollectionName, Field, FieldType, OnDelete, PackageName, Value};
use ferrobase_migrate::{addable_in_place, column_definition};
use rusqlite::Connection;

fn users() -> CollectionName {
    CollectionName::new(&PackageName::core(), "users").expect("name")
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
        cases.push((format!("f{index}_nullable"), Field { field_type: field_type.clone(), required: false, default: None }));
        if !matches!(field_type, FieldType::Relation { on_delete: OnDelete::SetNull, .. }) {
            cases.push((format!("f{index}_required"), Field { field_type: field_type.clone(), required: true, default: None }));
        }
        if let Some(default) = default {
            cases.push((
                format!("f{index}_default"),
                Field { field_type: field_type.clone(), required: false, default: Some(default.clone()) },
            ));
            cases.push((format!("f{index}_required_default"), Field { field_type, required: true, default: Some(default) }));
        }
    }
    cases
}

#[test]
fn addable_in_place_says_what_alter_table_add_column_does_on_a_table_with_rows() {
    for (name, field) in cases() {
        let conn = Connection::open_in_memory().expect("open");
        let on: bool = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).expect("pragma");
        assert!(on, "the bundled SQLite turns foreign keys on");
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY NOT NULL) STRICT; INSERT INTO users VALUES ('u');
             CREATE TABLE t (id TEXT PRIMARY KEY NOT NULL) STRICT; INSERT INTO t VALUES ('r');",
        )
        .expect("create");
        let definition = column_definition("t", &name, &field).expect("definition");
        let result = conn.execute_batch(&format!("ALTER TABLE t ADD COLUMN {definition}"));
        assert_eq!(result.is_ok(), addable_in_place(&field), "{definition}: {result:?}");
        if result.is_ok() {
            // The existing row has the default, or null.
            let value: rusqlite::types::Value = conn.query_row(&format!("SELECT \"{name}\" FROM t"), [], |r| r.get(0)).expect("select");
            assert_eq!(value == rusqlite::types::Value::Null, field.default.is_none(), "{definition}");
        }
    }
}
