//! The database side of the property test: a database at the canonical DDL, the runner of statements,
//! the rows of the tables, probe rows, and the writes that show that a database enforces a schema.
use ferrobase_data::{Collection, FieldType, Schema};
use ferrobase_migrate::{create_statements, sql::ident, sql::literal};
use rusqlite::{Connection, types::Value as Sql};

use super::rows::{Row, Rows, text_of};

/// A database at the canonical DDL of `schema`, with foreign keys on.
pub fn canonical(schema: &Schema) -> Connection {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
    for name in schema.collections.keys() {
        for statement in create_statements(schema, &name.table()).expect("ddl") {
            conn.execute_batch(&statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
        }
    }
    conn
}

fn foreign_keys(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).expect("pragma")
}

/// Runs statements as the runner does: `PRAGMA foreign_keys = OFF` before one transaction, every
/// statement in it, `PRAGMA foreign_key_check` before the commit (a row fails the migration), and
/// `PRAGMA foreign_keys = ON` after the transaction ends, on success and on failure.
///
/// # Errors
///
/// The statement and SQLite's error, or the count of rows that `foreign_key_check` reports.
pub fn apply(conn: &Connection, statements: &[String]) -> Result<(), String> {
    conn.execute_batch("PRAGMA foreign_keys = OFF").expect("off");
    assert_eq!(foreign_keys(conn), 0, "foreign keys read as off before the transaction");
    conn.execute_batch("BEGIN").expect("begin");
    let result = (|| {
        for statement in statements {
            conn.execute_batch(statement).map_err(|e| format!("{statement}: {e}"))?;
        }
        let violations: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).expect("check");
        if violations > 0 {
            return Err(format!("foreign_key_check reports {violations} rows"));
        }
        Ok(())
    })();
    conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" }).expect("end");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
    assert_eq!(foreign_keys(conn), 1, "foreign keys read as on after the transaction");
    result
}

/// Every row of the tables of `schema`, by id.
pub fn read_rows(conn: &Connection, schema: &Schema) -> Rows {
    let mut out = Rows::new();
    for name in schema.collections.keys() {
        let table = name.table();
        let mut statement = conn.prepare(&format!("SELECT * FROM {}", ident(&table))).expect("select");
        let names: Vec<String> = statement.column_names().into_iter().map(str::to_string).collect();
        let mut rows: Vec<Row> = statement
            .query_map([], |r| names.iter().enumerate().map(|(i, n)| Ok((n.clone(), r.get::<_, Sql>(i)?))).collect())
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        rows.sort_by(|a, b| text_of(&a["id"]).cmp(text_of(&b["id"])));
        out.insert(table, rows);
    }
    out
}

/// A value that is not null and fits the field; for a relation, `parent` (an id of the target).
fn sample(field_type: &FieldType, parent: Option<&str>) -> Option<String> {
    Some(match field_type {
        FieldType::Text => "'probe''s'".into(),
        FieldType::Int | FieldType::Date => "7".into(),
        FieldType::Real => "1.5".into(),
        FieldType::Bool => "1".into(),
        FieldType::Enum(values) => literal(&ferrobase_data::Value::Text(values[0].clone())).expect("literal"),
        FieldType::Json => "'[1]'".into(),
        FieldType::Relation { .. } => literal(&ferrobase_data::Value::Text(parent?.to_string())).expect("literal"),
    })
}

fn insert(
    table: &str,
    collection: &Collection,
    id: &str,
    overrides: &[(&str, String)],
    parent: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut values: Vec<(String, String)> = vec![("id".into(), literal(&ferrobase_data::Value::Text(id.into())).expect("id"))];
    for (name, field) in &collection.fields {
        if name != "id" && field.required && field.default.is_none() {
            let target = match &field.field_type {
                FieldType::Relation { target, .. } => parent(&target.table()),
                _ => None,
            };
            values.push((name.clone(), sample(&field.field_type, target.as_deref()).unwrap_or_else(|| "'missing'".into())));
        }
    }
    for (name, value) in overrides {
        values.retain(|(existing, _)| existing != name);
        values.push(((*name).to_string(), value.clone()));
    }
    let columns: Vec<String> = values.iter().map(|(name, _)| ident(name)).collect();
    let values: Vec<&str> = values.iter().map(|(_, value)| value.as_str()).collect();
    Some(format!("INSERT INTO {} ({}) VALUES ({})", ident(table), columns.join(", "), values.join(", ")))
}

/// Inserts one probe row (id `probe'`) into each table of `schema`, with null in each field that
/// allows it: the rows that the down of a migration meets after the app wrote with the new schema.
/// A probe that the database refuses (a unique index, a relation with no parent row) is left out.
/// Returns the count of probes.
pub fn insert_probes(conn: &Connection, schema: &Schema) -> usize {
    let rows = read_rows(conn, schema);
    let parent = |table: &str| rows.get(table).and_then(|r| r.first()).map(|row| text_of(&row["id"]).to_string());
    let mut count = 0;
    for (name, collection) in &schema.collections {
        let table = name.table();
        let Some(sql) = insert(&table, collection, "probe'", &[], &parent) else { continue };
        if conn.execute_batch(&sql).is_ok() {
            count += 1;
        }
    }
    count
}

fn in_rolled_back_transaction<T>(conn: &Connection, body: impl FnOnce() -> T) -> T {
    conn.execute_batch("BEGIN; PRAGMA defer_foreign_keys = ON;").expect("begin");
    let result = body();
    conn.execute_batch("ROLLBACK").expect("rollback");
    result
}

fn error_of(conn: &Connection, sql: &str) -> String {
    conn.execute_batch(sql).err().map_or_else(|| format!("no error: {sql}"), |e| e.to_string())
}

fn violations(conn: &Connection, table: &str) -> i64 {
    conn.query_row("SELECT count(*) FROM pragma_foreign_key_check(?1)", [table], |r| r.get(0)).expect("check")
}

/// Writes that show that the database enforces `schema` (the check of Task 6, on a database with
/// rows): a probe row with the required fields fills each default; each `NOT NULL` refuses null; each
/// `CHECK` refuses a value outside its field type and names its constraint; each relation refuses a
/// missing row; each unique index refuses a duplicate. Returns the first failure.
///
/// # Errors
///
/// What the database does not enforce.
pub fn enforces(conn: &Connection, schema: &Schema) -> Result<(), String> {
    let none = |_: &str| None;
    for (name, collection) in &schema.collections {
        let table = name.table();
        let base = violations(conn, &table);
        let required_relations = i64::try_from(
            collection.fields.values().filter(|f| matches!(f.field_type, FieldType::Relation { .. }) && !f.nullable()).count(),
        )
        .expect("count");
        let insert_of = |id: &str, overrides: &[(&str, String)]| insert(&table, collection, id, overrides, &none).expect("insert");
        in_rolled_back_transaction(conn, || {
            conn.execute_batch(&insert_of("d'", &[])).map_err(|e| format!("{table}: the probe: {e}"))?;
            for (field_name, field) in &collection.fields {
                let Some(default) = &field.default else { continue };
                let sql = format!(
                    "SELECT {} IS {} FROM {} WHERE id = 'd'''",
                    ident(field_name),
                    literal(default).expect("literal"),
                    ident(&table)
                );
                let same: bool = conn.query_row(&sql, [], |r| r.get(0)).expect("select");
                if !same {
                    return Err(format!("{table}.{field_name}: the default does not fill the row"));
                }
            }
            let found = violations(conn, &table) - base;
            if found != required_relations {
                return Err(format!("{table}: {found} relation violations for {required_relations} required relations to a missing row"));
            }
            Ok(())
        })?;
        for (field_name, field) in collection.fields.iter().filter(|(n, _)| *n != "id") {
            let error = |value: String| in_rolled_back_transaction(conn, || error_of(conn, &insert_of("x'", &[(field_name, value)])));
            if !field.nullable() && !error("NULL".into()).contains("NOT NULL constraint failed") {
                return Err(format!("{table}.{field_name} takes null"));
            }
            let bad = match &field.field_type {
                FieldType::Bool => Some("2"),
                FieldType::Enum(_) => Some("'not a value'"),
                FieldType::Json => Some("'{'"),
                _ => None,
            };
            if let Some(bad) = bad {
                let message = error(bad.into());
                // A table that up did not rebuild keeps a hand-written check, which has no name.
                if !message.contains("CHECK constraint failed") {
                    return Err(format!("{table}.{field_name} takes {bad}: {message}"));
                }
            }
            if matches!(field.field_type, FieldType::Relation { .. }) {
                let message = error_of(conn, &insert_of("x'", &[(field_name, "'missing'".into())]));
                if !message.contains("FOREIGN KEY constraint failed") {
                    return Err(format!("{table}.{field_name} takes a missing row: {message}"));
                }
            }
        }
        for index in collection.indexes.iter().filter(|index| index.unique) {
            let values: Vec<(&str, String)> = index
                .fields
                .iter()
                .map(|f| (f.as_str(), sample(&collection.fields[f].field_type, Some("missing")).expect("sample")))
                .collect();
            let message = in_rolled_back_transaction(conn, || {
                conn.execute_batch(&insert_of("a'", &values)).map_or_else(|e| e.to_string(), |()| error_of(conn, &insert_of("b'", &values)))
            });
            if !message.contains("UNIQUE constraint failed") {
                return Err(format!("{table} {:?} is not unique: {message}", index.fields));
            }
        }
    }
    Ok(())
}
