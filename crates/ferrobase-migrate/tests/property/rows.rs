//! Random rows that are valid for a schema: required fields set, enum members, valid JSON, relations
//! to existing rows (or null where the field is nullable), unique indexes respected. Values are
//! adversarial: null where allowed, quotes, `;`, `--`, newlines, non-ASCII, the limits of `i64`,
//! integers above 2^53, large and tiny reals, JSON objects, arrays and scalars.
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{FieldType, Schema, test_id};
use rusqlite::{Connection, types::Value as Sql};

use super::{
    pick::Picker,
    schemas::{DATES, INTS, JSONS, REALS, TEXTS},
};

/// One row: column name to stored value, with `id`, `_version`, `_seq`, and `_doc` for a collection with search.
pub type Row = BTreeMap<String, Sql>;
/// The rows of each table, in id order.
pub type Rows = BTreeMap<String, Vec<Row>>;

/// The id of row `r` of a table: the test id of the table's short name and `r`.
fn id(short: &str, r: usize) -> String {
    test_id(&format!("{short}{r}"))
}

fn small(r: usize) -> i64 {
    i64::try_from(r).expect("small")
}

/// A value for row `r` of a field; `None` stands for a relation that `rows_for` fills.
fn value(field_type: &FieldType, nullable: bool, r: usize, p: &mut Picker) -> Sql {
    if nullable && p.chance(1, 4) {
        return Sql::Null;
    }
    match field_type {
        FieldType::Text => {
            let base = *p.pick(&TEXTS);
            Sql::Text(if p.chance(3, 4) { format!("{base}{r}") } else { base.to_string() })
        }
        FieldType::Int => Sql::Integer(if p.chance(1, 2) { *p.pick(&INTS) } else { 1000 + 7 * small(r) }),
        FieldType::Real => Sql::Real(if p.chance(1, 2) { *p.pick(&REALS) } else { f64::from(u32::try_from(r).expect("r")) + 0.25 }),
        FieldType::Bool => Sql::Integer(i64::from(p.chance(1, 2))),
        FieldType::Date => Sql::Integer(if p.chance(1, 2) { *p.pick(&DATES) } else { 86_400_000 * small(r) }),
        FieldType::Enum(values) => Sql::Text(p.pick(values).clone()),
        FieldType::Json => Sql::Text((*p.pick(&JSONS)).to_string()),
        FieldType::Relation { .. } => Sql::Null,
        FieldType::File(_) | FieldType::Yjs(_) => Sql::Text(test_id("file")),
    }
}

/// The key of a row in a unique index, or `None` when one of its values is null (SQLite lets
/// rows with a null in a unique index repeat).
pub fn unique_key(row: &BTreeMap<String, Sql>, fields: &[String]) -> Option<Vec<KeyPart>> {
    fields.iter().map(|f| KeyPart::of(row.get(f).unwrap_or(&Sql::Null))).collect()
}

/// A value as SQLite compares it in an index: numbers by value, text by bytes.
#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub enum KeyPart {
    /// A number.
    Number(f64, i128),
    /// Text.
    Text(String),
}

impl KeyPart {
    /// The key part of a stored value, `None` for null.
    pub fn of(value: &Sql) -> Option<KeyPart> {
        match value {
            Sql::Null => None,
            Sql::Integer(i) => Some(KeyPart::Number(i.to_string().parse().expect("f64"), i128::from(*i))),
            Sql::Real(r) => Some(KeyPart::Number(*r, real_key(*r))),
            Sql::Text(t) => Some(KeyPart::Text(t.clone())),
            Sql::Blob(_) => panic!("no blob"),
        }
    }
}

/// An exact integer for an integral real, else a value that no integer has.
fn real_key(r: f64) -> i128 {
    if r.fract() == 0.0 && r.abs() < 1e30 { format!("{r:.0}").parse().unwrap_or(i128::MAX) } else { i128::MAX }
}

/// Two key parts are equal as SQLite compares them.
pub fn same_key(a: &[KeyPart], b: &[KeyPart]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (KeyPart::Number(fx, ix), KeyPart::Number(fy, iy)) => {
                if *ix != i128::MAX && *iy != i128::MAX {
                    ix == iy
                } else {
                    fx == fy
                }
            }
            (KeyPart::Text(x), KeyPart::Text(y)) => x == y,
            _ => false,
        })
}

/// Valid rows for `schema` from `seed`: zero to five rows for each table.
pub fn rows_for(schema: &Schema, seed: u64) -> Rows {
    let mut p = Picker::new(seed);
    let ids: BTreeMap<String, Vec<String>> =
        schema.collections.keys().map(|name| (name.table(), (0..p.below(6)).map(|r| id(name.short(), r)).collect())).collect();
    let mut rows: Rows = BTreeMap::new();
    for (name, collection) in &schema.collections {
        let table = name.table();
        let mut list = Vec::new();
        for (r, row_id) in ids[&table].iter().enumerate() {
            let mut row = Row::new();
            row.insert("id".into(), Sql::Text(row_id.clone()));
            row.insert("_version".into(), Sql::Integer(1 + small(p.below(3))));
            row.insert("_seq".into(), Sql::Integer(small(p.below(50))));
            if collection.search.is_some() {
                // Keys with gaps, as deletes leave them: a rebuild that let SQLite assign the keys again
                // would give 1, 2, 3 and not keep them.
                row.insert("_doc".into(), Sql::Integer(1 + 3 * i64::try_from(r).expect("row number")));
            }
            for (field_name, field) in collection.fields.iter().filter(|(n, _)| *n != "id") {
                let mut v = value(&field.field_type, field.nullable(), r, &mut p);
                if let FieldType::Relation { target, .. } = &field.field_type {
                    let parents = &ids[&target.table()];
                    v = if parents.is_empty() || (field.nullable() && p.chance(1, 4)) {
                        Sql::Null
                    } else {
                        Sql::Text(p.pick(parents).clone())
                    };
                }
                if v == Sql::Null && !field.nullable() {
                    // A required relation with no parent row, or a default field: the default fills it
                    // only for an insert that leaves it out, so give the default's value here.
                    match &field.default {
                        Some(default) => v = stored_default(default),
                        None => v = Sql::Text(test_id("no parent")),
                    }
                }
                row.insert(field_name.clone(), v);
            }
            list.push(row);
        }
        rows.insert(table, list);
    }
    fix_up(schema, &mut rows);
    rows
}

/// The stored value of a default.
pub fn stored_default(value: &ferrobase_data::Value) -> Sql {
    use ferrobase_data::Value as V;
    match value {
        V::Null => Sql::Null,
        V::Bool(b) => Sql::Integer(i64::from(*b)),
        V::Int(i) => Sql::Integer(*i),
        V::Real(r) => Sql::Real(*r),
        V::Text(t) => Sql::Text(t.clone()),
        V::Json(j) => Sql::Text(j.to_string()),
        V::StoredJson(j) => Sql::Text(j.text().to_string()),
    }
}

/// Removes rows until every unique index holds and every relation points to a row: a duplicate in a
/// unique index is removed (the first row stays), a relation to a removed row becomes null where the
/// field allows it, else its row is removed too.
fn fix_up(schema: &Schema, rows: &mut Rows) {
    loop {
        let mut changed = false;
        for (name, collection) in &schema.collections {
            let table = name.table();
            let list = rows.get_mut(&table).expect("table");
            for index in collection.indexes.iter().filter(|i| i.unique) {
                let mut seen: Vec<Vec<KeyPart>> = Vec::new();
                let before = list.len();
                list.retain(|row| match unique_key(row, &index.fields) {
                    Some(key) if seen.iter().any(|s| same_key(s, &key)) => false,
                    Some(key) => {
                        seen.push(key);
                        true
                    }
                    None => true,
                });
                changed |= list.len() != before;
            }
        }
        let present: BTreeMap<String, BTreeSet<String>> = rows
            .iter()
            .map(|(t, list)| {
                (
                    t.clone(),
                    list.iter().filter_map(|row| if let Some(Sql::Text(i)) = row.get("id") { Some(i.clone()) } else { None }).collect(),
                )
            })
            .collect();
        for (name, collection) in &schema.collections {
            let list = rows.get_mut(&name.table()).expect("table");
            for (field_name, field) in &collection.fields {
                let FieldType::Relation { target, .. } = &field.field_type else { continue };
                let parents = &present[&target.table()];
                let before = list.len();
                list.retain_mut(|row| match row.get(field_name) {
                    Some(Sql::Text(parent)) if !parents.contains(parent) => {
                        if field.nullable() {
                            row.insert(field_name.clone(), Sql::Null);
                            true
                        } else {
                            false
                        }
                    }
                    _ => true,
                });
                changed |= list.len() != before;
            }
        }
        if !changed {
            break;
        }
    }
    for list in rows.values_mut() {
        list.sort_by(|a, b| text_of(&a["id"]).cmp(text_of(&b["id"])));
    }
}

/// The text of a text value.
pub fn text_of(value: &Sql) -> &str {
    match value {
        Sql::Text(t) => t,
        other => panic!("not text: {other:?}"),
    }
}

/// Inserts the rows with foreign keys off, then checks that no relation dangles.
pub fn insert(conn: &Connection, rows: &Rows) {
    conn.execute_batch("PRAGMA foreign_keys = OFF").expect("off");
    for (table, list) in rows {
        for row in list {
            let columns: Vec<String> = row.keys().map(|c| format!("\"{c}\"")).collect();
            let marks: Vec<&str> = row.keys().map(|_| "?").collect();
            // Allowed text built from a variable: the table and the columns come from a random schema, so only the
            // names are in the text; every value is bound.
            let sql = format!("INSERT INTO \"{table}\" ({}) VALUES ({})", columns.join(", "), marks.join(", "));
            conn.execute(&sql, rusqlite::params_from_iter(row.values())).unwrap_or_else(|e| panic!("{sql} {row:?}: {e}"));
        }
    }
    let violations: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).expect("check");
    assert_eq!(violations, 0, "the rows strategy makes valid relations");
    conn.execute_batch("PRAGMA foreign_keys = ON").expect("on");
}
