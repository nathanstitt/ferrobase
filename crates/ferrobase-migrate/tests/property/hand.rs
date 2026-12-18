//! A renderer of hand-written DDL for a schema: what a developer might write instead of the
//! generator's canonical DDL. Lower-case keywords, unquoted identifiers, another column order
//! (`_seq` and `_version` first, the fields in reverse order, `id` last), unnamed `CHECK`s (on the column for
//! every second field, as a table constraint for the others; `+` before the upper bound of an int), a column-level `UNIQUE` in place of a
//! unique index of one field, and other index names. A collection with search gets `_doc integer primary key` and the
//! table constraint `unique (id)`, and the objects of its search index on one line each, with lower-case keywords.
use ferrobase_data::{FieldType, MAX_DATE, MAX_INT, OnDelete, Schema, Value};
use ferrobase_migrate::sql::literal;
use rusqlite::Connection;

/// The hand-written statements of every table of `schema`.
pub fn statements(schema: &Schema) -> Vec<String> {
    let mut out = Vec::new();
    for (name, collection) in &schema.collections {
        let table = name.table();
        // Allowed text built from a variable (to the end of this file): the DDL is written by hand, in another spelling than
        // the generator's, from a random schema, to test that the shape reader reads either; no statement can be static.
        let mut lines = vec!["_seq integer not null default 0".to_string(), "_version integer not null default 1".to_string()];
        let mut table_checks = Vec::new();
        let unique_columns: Vec<&String> =
            collection.indexes.iter().filter(|i| i.unique && i.fields.len() == 1).map(|i| &i.fields[0]).collect();
        for (position, (field_name, field)) in collection.fields.iter().rev().filter(|(n, _)| *n != "id").enumerate() {
            let sql_type = match field.field_type {
                FieldType::Int | FieldType::Bool | FieldType::Date => "integer",
                FieldType::Real => "real",
                _ => "text",
            };
            let mut line = format!("{field_name} {sql_type}");
            if !field.nullable() {
                line.push_str(" not null");
            }
            if let Some(default) = &field.default {
                line.push_str(&format!(" default {}", literal(default).expect("literal")));
            }
            if unique_columns.contains(&field_name) {
                line.push_str(" unique");
            }
            let check = match &field.field_type {
                FieldType::Bool => Some(format!("{field_name} in (0,1)")),
                FieldType::Enum(values) => {
                    let values: Vec<String> = values.iter().map(|v| literal(&Value::Text(v.clone())).expect("literal")).collect();
                    Some(format!("{field_name} in ({})", values.join(",")))
                }
                FieldType::Json => Some(format!("json_valid( {field_name} )")),
                FieldType::Int => Some(format!("{field_name} between -{MAX_INT} and +{MAX_INT}")),
                FieldType::Date => Some(format!("{field_name} between -{MAX_DATE} and {MAX_DATE}")),
                _ => None,
            };
            if let Some(check) = check {
                if position % 2 == 0 {
                    line.push_str(&format!(" check ({check})"));
                } else {
                    table_checks.push(format!("check ({check})"));
                }
            }
            if let FieldType::Relation { target, on_delete } = &field.field_type {
                let action = match on_delete {
                    OnDelete::Restrict => "restrict",
                    OnDelete::Cascade => "cascade",
                    OnDelete::SetNull => "set null",
                };
                line.push_str(&format!(" references {}(id) on delete {action}", target.table()));
            }
            lines.push(line);
        }
        if collection.search.is_some() {
            // The layout with the document key: `id` is unique by a table constraint.
            lines.push("id text not null".into());
            lines.push("_doc integer primary key".into());
            table_checks.push("unique (id)".into());
        } else {
            lines.push("id text not null primary key".into());
        }
        lines.extend(table_checks);
        out.push(format!("create table {table} (\n  {}\n) strict", lines.join(",\n  ")));
        for (number, index) in collection.indexes.iter().enumerate() {
            if index.unique && index.fields.len() == 1 {
                continue;
            }
            let unique = if index.unique { "unique " } else { "" };
            out.push(format!("create {unique}index {table}_by_{number} on {table} ({})", index.fields.join(",")));
        }
        out.push(format!("create index {table}_by_seq on {table} (_seq)"));
        out.extend(ferrobase_migrate::search_statements(schema, &table).expect("search statements").iter().map(|s| by_hand(s)));
    }
    out
}

/// A canonical search statement as a developer might write it: on one line, with lower-case keywords. The
/// stored SQL differs from the canonical text, and its normal form is the same.
fn by_hand(statement: &str) -> String {
    let words = [
        ("CREATE VIRTUAL TABLE ", "create virtual table "),
        (" USING ", " using "),
        ("CREATE TRIGGER ", "create trigger "),
        (" AFTER INSERT ON ", " after insert on "),
        (" AFTER DELETE ON ", " after delete on "),
        (" AFTER UPDATE OF ", " after update of "),
        ("WHEN ", "when "),
        (" IS NOT ", " is not "),
        (" OR ", " or "),
        (" BEGIN", " begin"),
        ("INSERT INTO ", "insert into "),
        (" VALUES ", " values "),
        ("END;", "end;"),
    ];
    let mut text = statement.replace("\n    ", " ").replace('\n', " ");
    for (upper, lower) in words {
        text = text.replace(upper, lower);
    }
    text
}

/// A database made by the hand-written DDL of `schema`, with foreign keys on.
pub fn database(schema: &Schema) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
    for statement in statements(schema) {
        conn.execute_batch(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    conn
}
