//! Test support: tables for a schema, in the form of the canonical DDL of the migration generator.
//!
//! The canonical DDL lives in `ferrobase-migrate` (`create_statements`), which depends on this crate,
//! so this crate's tests cannot use it. A test in `ferrobase-migrate` (`tests/data_support_ddl.rs`)
//! includes this file and checks that it makes the same shape as the canonical DDL for a sample schema.
use ferrobase_data::{Field, FieldType, MAX_DATE, MAX_INT, OnDelete, Schema, Value};

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The SQL literal of a default.
fn literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(flag) => i64::from(*flag).to_string(),
        Value::Int(int) => int.to_string(),
        Value::Real(real) => format!("{real:?}"),
        Value::Text(text) => quoted(text),
        Value::Json(json) => quoted(&json.to_string()),
    }
}

fn column(name: &str, field: &Field) -> String {
    let mut sql = match &field.field_type {
        FieldType::Text => format!("\"{name}\" TEXT"),
        FieldType::Int => format!("\"{name}\" INTEGER CHECK (\"{name}\" BETWEEN -{MAX_INT} AND {MAX_INT})"),
        FieldType::Date => format!("\"{name}\" INTEGER CHECK (\"{name}\" BETWEEN -{MAX_DATE} AND {MAX_DATE})"),
        FieldType::Real => format!("\"{name}\" REAL"),
        FieldType::Bool => format!("\"{name}\" INTEGER CHECK (\"{name}\" IN (0, 1))"),
        FieldType::Enum(values) => {
            let list: Vec<String> = values.iter().map(|value| quoted(value)).collect();
            format!("\"{name}\" TEXT CHECK (\"{name}\" IN ({}))", list.join(", "))
        }
        FieldType::Json => format!("\"{name}\" TEXT CHECK (json_valid(\"{name}\"))"),
        FieldType::File(_) => format!("\"{name}\" TEXT CHECK (length(\"{name}\") = 26)"),
        FieldType::Relation { target, on_delete } => {
            let action = match on_delete {
                OnDelete::Restrict => "RESTRICT",
                OnDelete::Cascade => "CASCADE",
                OnDelete::SetNull => "SET NULL",
            };
            format!("\"{name}\" TEXT REFERENCES \"{}\"(\"id\") ON DELETE {action}", target.table())
        }
    };
    match &field.default {
        Some(default) => sql.push_str(&format!(" NOT NULL DEFAULT {}", literal(default))),
        None if field.required => sql.push_str(" NOT NULL"),
        None => {}
    }
    sql
}

/// `CREATE TABLE` statements for every collection of the schema, as the generator will write them:
/// `STRICT`, `id TEXT PRIMARY KEY`, the fields in name order, then `_version` and `_seq`, and the
/// index on `_seq`. A collection with search has the layout with `_doc` (`id TEXT NOT NULL UNIQUE`, then
/// `"_doc" INTEGER PRIMARY KEY` last), and the objects of its search index after the index on `_seq`.
pub fn ddl(schema: &Schema) -> String {
    let mut sql = String::new();
    for (name, collection) in &schema.collections {
        let table = name.table();
        let id = if collection.search.is_some() { "\"id\" TEXT NOT NULL UNIQUE" } else { "\"id\" TEXT PRIMARY KEY" };
        let mut columns = vec![id.to_string()];
        columns.extend(collection.fields.iter().filter(|(field, _)| *field != "id").map(|(field, spec)| column(field, spec)));
        columns.push("\"_version\" INTEGER NOT NULL DEFAULT 1".into());
        columns.push("\"_seq\" INTEGER NOT NULL DEFAULT 0".into());
        if collection.search.is_some() {
            columns.push("\"_doc\" INTEGER PRIMARY KEY".into());
        }
        sql.push_str(&format!("CREATE TABLE \"{table}\" ({}) STRICT;\n", columns.join(", ")));
        sql.push_str(&format!("CREATE INDEX \"ix_{table}:_seq\" ON \"{table}\" (\"_seq\");\n"));
        if let Some(index) = &collection.search {
            for statement in ferrobase_data::engine().objects(&table, index).create {
                sql.push_str(&statement);
                sql.push('\n');
            }
        }
    }
    sql
}
