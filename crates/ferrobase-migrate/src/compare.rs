//! The differences between two shapes, each with one plain sentence for the developer.
//!
//! `compare(current, wanted)` lists what the current database has that the schema does not want,
//! and what the schema wants that the database does not have. The sentences are what `serve` prints
//! when it refuses to start, so each names the table and the column and gives both values.
//!
//! The order is fixed: by table name, then by kind (table, table options, columns, table checks,
//! indexes, search objects, other objects), then by name.
use std::{collections::BTreeMap, fmt};

use crate::shape::{Check, Clause, Column, IndexShape, Reference, SchemaObject, SearchObject, Shape, Table};

/// One difference between the current shape and the wanted shape.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Difference {
    /// The schema wants a table that the database does not have.
    TableMissing {
        /// The table.
        table: String,
    },
    /// The database has a table that the schema does not declare.
    TableExtra {
        /// The table.
        table: String,
    },
    /// The table is `STRICT` in one and not in the other.
    Strict {
        /// The table.
        table: String,
        /// True when the database's table is `STRICT`.
        current: bool,
    },
    /// The table is `WITHOUT ROWID` in one and not in the other.
    WithoutRowid {
        /// The table.
        table: String,
        /// True when the database's table is `WITHOUT ROWID`.
        current: bool,
    },
    /// The schema wants a column that the table does not have.
    ColumnMissing {
        /// The table.
        table: String,
        /// The column.
        column: String,
    },
    /// The table has a column that the schema does not declare.
    ColumnExtra {
        /// The table.
        table: String,
        /// The column.
        column: String,
    },
    /// The column is in both and differs.
    ColumnChanged {
        /// The table.
        table: String,
        /// The column.
        column: String,
        /// What differs, in a fixed order. Never empty.
        what: Vec<ColumnChange>,
    },
    /// The schema wants a table check that the table does not have.
    CheckMissing {
        /// The table.
        table: String,
        /// The check.
        check: Check,
    },
    /// The table has a table check that the schema does not want.
    CheckExtra {
        /// The table.
        table: String,
        /// The check.
        check: Check,
    },
    /// The schema wants an index that the table does not have.
    IndexMissing {
        /// The table.
        table: String,
        /// The index that the schema wants.
        index: IndexShape,
    },
    /// The table has an index that the schema does not want.
    IndexExtra {
        /// The table.
        table: String,
        /// The index in the database.
        index: IndexShape,
    },
    /// The schema wants an object of the table's search index that the database does not have.
    SearchMissing {
        /// The table.
        table: String,
        /// The object that the schema wants.
        object: SearchObject,
    },
    /// The table has an object of a search index that the schema does not want.
    SearchExtra {
        /// The table.
        table: String,
        /// The object in the database.
        object: SearchObject,
    },
    /// An object of the search index is in both, with another normal text.
    SearchChanged {
        /// The table.
        table: String,
        /// The name of the object.
        name: String,
        /// The normal text in the database.
        current: String,
        /// The normal text that the schema wants.
        wanted: String,
    },
    /// The database has a view, trigger or virtual table that the schema does not declare.
    ObjectExtra {
        /// The object.
        object: SchemaObject,
    },
    /// The wanted shape has a view, trigger or virtual table that the database does not have.
    ObjectMissing {
        /// The object.
        object: SchemaObject,
    },
}

/// One way in which a column differs. `current` is the database's value, `wanted` the schema's.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ColumnChange {
    /// The declared type.
    Type {
        /// In the database.
        current: String,
        /// In the schema.
        wanted: String,
    },
    /// `NOT NULL`.
    NotNull {
        /// In the database.
        current: bool,
        /// In the schema.
        wanted: bool,
    },
    /// The default, in normal form.
    Default {
        /// In the database.
        current: Option<String>,
        /// In the schema.
        wanted: Option<String>,
    },
    /// Whether the column is in the primary key.
    PrimaryKey {
        /// In the database.
        current: bool,
        /// In the schema.
        wanted: bool,
    },
    /// The table and column that the foreign key points to, if any.
    ReferenceTarget {
        /// In the database: table and column.
        current: Option<(String, String)>,
        /// In the schema: table and column.
        wanted: Option<(String, String)>,
    },
    /// The `ON DELETE` action of a foreign key that both have.
    OnDelete {
        /// In the database.
        current: String,
        /// In the schema.
        wanted: String,
    },
    /// The `ON UPDATE` action of a foreign key that both have.
    OnUpdate {
        /// In the database.
        current: String,
        /// In the schema.
        wanted: String,
    },
    /// The column's `CHECK`, in normal form.
    Check {
        /// In the database.
        current: Option<String>,
        /// In the schema.
        wanted: Option<String>,
    },
    /// The `COLLATE`; `None` is `BINARY`.
    Collation {
        /// In the database.
        current: Option<String>,
        /// In the schema.
        wanted: Option<String>,
    },
    /// A clause that the database has on a constraint of the column and the schema does not.
    ClauseExtra {
        /// The clause.
        clause: Clause,
    },
    /// A clause that the schema has on a constraint of the column and the database does not.
    ClauseMissing {
        /// The clause.
        clause: Clause,
    },
    /// Whether the column is generated.
    Generated {
        /// In the database.
        current: bool,
        /// In the schema.
        wanted: bool,
    },
}

fn target(reference: Option<&Reference>) -> Option<(String, String)> {
    reference.map(|r| (r.table.clone(), r.column.clone()))
}

fn column_changes(current: &Column, wanted: &Column) -> Vec<ColumnChange> {
    let mut what = Vec::new();
    if current.sql_type != wanted.sql_type {
        what.push(ColumnChange::Type { current: current.sql_type.clone(), wanted: wanted.sql_type.clone() });
    }
    if current.not_null != wanted.not_null {
        what.push(ColumnChange::NotNull { current: current.not_null, wanted: wanted.not_null });
    }
    if current.default != wanted.default {
        what.push(ColumnChange::Default { current: current.default.clone(), wanted: wanted.default.clone() });
    }
    if current.primary_key != wanted.primary_key {
        what.push(ColumnChange::PrimaryKey { current: current.primary_key, wanted: wanted.primary_key });
    }
    let (current_target, wanted_target) = (target(current.references.as_ref()), target(wanted.references.as_ref()));
    if current_target != wanted_target {
        what.push(ColumnChange::ReferenceTarget { current: current_target, wanted: wanted_target });
    }
    if let (Some(current), Some(wanted)) = (&current.references, &wanted.references) {
        if current.on_delete != wanted.on_delete {
            what.push(ColumnChange::OnDelete { current: current.on_delete.clone(), wanted: wanted.on_delete.clone() });
        }
        if current.on_update != wanted.on_update {
            what.push(ColumnChange::OnUpdate { current: current.on_update.clone(), wanted: wanted.on_update.clone() });
        }
    }
    if current.check != wanted.check {
        let text = |check: &Option<Check>| check.as_ref().map(|c| c.text.clone());
        what.push(ColumnChange::Check { current: text(&current.check), wanted: text(&wanted.check) });
    }
    if current.collation != wanted.collation {
        what.push(ColumnChange::Collation { current: current.collation.clone(), wanted: wanted.collation.clone() });
    }
    what.extend(current.clauses.difference(&wanted.clauses).map(|clause| ColumnChange::ClauseExtra { clause: clause.clone() }));
    what.extend(wanted.clauses.difference(&current.clauses).map(|clause| ColumnChange::ClauseMissing { clause: clause.clone() }));
    if current.generated != wanted.generated {
        what.push(ColumnChange::Generated { current: current.generated, wanted: wanted.generated });
    }
    what
}

/// The items of `current` that `wanted` lacks, and the reverse, counting repeats: an item twice in
/// `current` and once in `wanted` is one extra.
fn multiset_difference<'a, T: Ord>(current: &'a [T], wanted: &'a [T]) -> (Vec<&'a T>, Vec<&'a T>) {
    let mut counts: BTreeMap<&T, isize> = BTreeMap::new();
    for item in current {
        *counts.entry(item).or_default() += 1;
    }
    for item in wanted {
        *counts.entry(item).or_default() -= 1;
    }
    let (mut extra, mut missing) = (Vec::new(), Vec::new());
    for (item, count) in counts {
        if count > 0 {
            // The current items of this identity that are beyond the wanted count, last first by name order.
            let mut same: Vec<&T> = current.iter().filter(|other| *other == item).collect();
            extra.extend(same.drain(same.len() - count.unsigned_abs()..));
        } else {
            missing.extend(std::iter::repeat_n(item, count.unsigned_abs()));
        }
    }
    (extra, missing)
}

fn compare_tables(name: &str, current: &Table, wanted: &Table, out: &mut Vec<Difference>) {
    let table = || name.to_string();
    if current.strict != wanted.strict {
        out.push(Difference::Strict { table: table(), current: current.strict });
    }
    if current.without_rowid != wanted.without_rowid {
        out.push(Difference::WithoutRowid { table: table(), current: current.without_rowid });
    }
    let by_name = |t: &'_ Table| t.columns.iter().map(|c| (c.name.clone(), c.clone())).collect::<BTreeMap<_, _>>();
    let (current_columns, wanted_columns) = (by_name(current), by_name(wanted));
    for (column, wanted_column) in &wanted_columns {
        match current_columns.get(column) {
            None => out.push(Difference::ColumnMissing { table: table(), column: column.clone() }),
            Some(current_column) => {
                let what = column_changes(current_column, wanted_column);
                if !what.is_empty() {
                    out.push(Difference::ColumnChanged { table: table(), column: column.clone(), what });
                }
            }
        }
    }
    for column in current_columns.keys().filter(|column| !wanted_columns.contains_key(*column)) {
        out.push(Difference::ColumnExtra { table: table(), column: column.clone() });
    }
    for check in current.checks.difference(&wanted.checks) {
        out.push(Difference::CheckExtra { table: table(), check: check.clone() });
    }
    for check in wanted.checks.difference(&current.checks) {
        out.push(Difference::CheckMissing { table: table(), check: check.clone() });
    }
    let (extra, missing) = multiset_difference(&current.indexes, &wanted.indexes);
    out.extend(missing.into_iter().map(|index| Difference::IndexMissing { table: table(), index: index.clone() }));
    out.extend(extra.into_iter().map(|index| Difference::IndexExtra { table: table(), index: index.clone() }));
    let by_name = |t: &'_ Table| t.search.iter().map(|o| (o.name.clone(), o.clone())).collect::<BTreeMap<_, _>>();
    let (current_search, wanted_search) = (by_name(current), by_name(wanted));
    for (name, wanted_object) in &wanted_search {
        match current_search.get(name) {
            None => out.push(Difference::SearchMissing { table: table(), object: wanted_object.clone() }),
            Some(current_object) if current_object != wanted_object => out.push(Difference::SearchChanged {
                table: table(),
                name: name.clone(),
                current: current_object.normal.clone(),
                wanted: wanted_object.normal.clone(),
            }),
            Some(_) => {}
        }
    }
    for object in current_search.iter().filter(|(name, _)| !wanted_search.contains_key(*name)).map(|(_, object)| object) {
        out.push(Difference::SearchExtra { table: table(), object: object.clone() });
    }
}

impl Difference {
    /// The sort key: table, kind, name.
    fn key(&self) -> (&str, u8, String) {
        match self {
            Difference::TableMissing { table } => (table, 0, String::new()),
            Difference::TableExtra { table } => (table, 1, String::new()),
            Difference::Strict { table, .. } => (table, 2, String::new()),
            Difference::WithoutRowid { table, .. } => (table, 3, String::new()),
            Difference::ColumnMissing { table, column } => (table, 4, column.clone()),
            Difference::ColumnExtra { table, column } => (table, 5, column.clone()),
            Difference::ColumnChanged { table, column, .. } => (table, 6, column.clone()),
            Difference::CheckMissing { table, check } => (table, 7, check.text.clone()),
            Difference::CheckExtra { table, check } => (table, 8, check.text.clone()),
            Difference::IndexMissing { table, index } => (table, 9, format!("{index}")),
            Difference::IndexExtra { table, index } => (table, 10, format!("{} {index}", index.name)),
            Difference::SearchMissing { table, object } => (table, 11, object.name.clone()),
            Difference::SearchExtra { table, object } => (table, 12, object.name.clone()),
            Difference::SearchChanged { table, name, .. } => (table, 13, name.clone()),
            Difference::ObjectMissing { object } => (&object.table, 14, object.name.clone()),
            Difference::ObjectExtra { object } => (&object.table, 15, object.name.clone()),
        }
    }
}

/// The differences between the current shape (of the database) and the wanted shape (of the schema),
/// in a fixed order. Equal shapes give an empty list.
#[must_use]
pub fn compare(current: &Shape, wanted: &Shape) -> Vec<Difference> {
    let mut out = Vec::new();
    for (name, wanted_table) in &wanted.tables {
        match current.tables.get(name) {
            None => out.push(Difference::TableMissing { table: name.clone() }),
            Some(current_table) => compare_tables(name, current_table, wanted_table, &mut out),
        }
    }
    for name in current.tables.keys().filter(|name| !wanted.tables.contains_key(*name)) {
        out.push(Difference::TableExtra { table: name.clone() });
    }
    let (extra, missing) = multiset_difference(&current.objects, &wanted.objects);
    out.extend(extra.into_iter().map(|object| Difference::ObjectExtra { object: object.clone() }));
    out.extend(missing.into_iter().map(|object| Difference::ObjectMissing { object: object.clone() }));
    out.sort_by(|a, b| a.key().cmp(&b.key()));
    out
}

fn or_none(value: Option<&String>, none: &str) -> String {
    value.map_or_else(|| none.to_string(), Clone::clone)
}

impl fmt::Display for ColumnChange {
    /// The predicate of a sentence whose subject is the column: `is INTEGER in the database and TEXT in the schema`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pair =
            |f: &mut fmt::Formatter<'_>, current: &str, wanted: &str| write!(f, "{current} in the database and {wanted} in the schema");
        match self {
            ColumnChange::Type { current, wanted } => {
                f.write_str("is ")?;
                pair(f, current, wanted)
            }
            ColumnChange::NotNull { current: true, .. } => f.write_str("is NOT NULL in the database and can hold null in the schema"),
            ColumnChange::NotNull { .. } => f.write_str("can hold null in the database and is NOT NULL in the schema"),
            ColumnChange::Default { current, wanted } => {
                let text = |value: &Option<String>| value.as_ref().map_or_else(|| "no default".to_string(), |v| format!("the default {v}"));
                write!(f, "has ")?;
                pair(f, &text(current), &text(wanted))
            }
            ColumnChange::PrimaryKey { current: true, .. } => f.write_str("is in the primary key in the database and not in the schema"),
            ColumnChange::PrimaryKey { .. } => f.write_str("is not in the primary key in the database and is in the schema"),
            ColumnChange::ReferenceTarget { current, wanted } => {
                let text =
                    |value: &Option<(String, String)>| value.as_ref().map_or_else(|| "nothing".to_string(), |(t, c)| format!("{t}.{c}"));
                write!(f, "references ")?;
                pair(f, &text(current), &text(wanted))
            }
            ColumnChange::OnDelete { current, wanted } => {
                f.write_str("has ")?;
                pair(f, &format!("ON DELETE {current}"), &format!("ON DELETE {wanted}"))
            }
            ColumnChange::OnUpdate { current, wanted } => {
                f.write_str("has ")?;
                pair(f, &format!("ON UPDATE {current}"), &format!("ON UPDATE {wanted}"))
            }
            ColumnChange::Check { current, wanted } => {
                let text = |value: &Option<String>| value.as_ref().map_or_else(|| "no check".to_string(), |v| format!("the check {v}"));
                f.write_str("has ")?;
                pair(f, &text(current), &text(wanted))
            }
            ColumnChange::Collation { current, wanted } => {
                f.write_str("has the collation ")?;
                pair(f, &or_none(current.as_ref(), "BINARY"), &or_none(wanted.as_ref(), "BINARY"))
            }
            ColumnChange::ClauseExtra { clause } => write!(f, "has {clause} in the database and not in the schema"),
            ColumnChange::ClauseMissing { clause } => write!(f, "has no {clause} in the database and has it in the schema"),
            ColumnChange::Generated { current: true, .. } => {
                f.write_str("is a generated column in the database and an ordinary column in the schema")
            }
            ColumnChange::Generated { .. } => f.write_str("is an ordinary column in the database and a generated column in the schema"),
        }
    }
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Difference::TableMissing { table } => write!(f, "the database has no table {table}"),
            Difference::TableExtra { table } => write!(f, "the database has the table {table}, which the schema does not declare"),
            Difference::Strict { table, current: false } => {
                write!(f, "the table {table} is not STRICT in the database and is STRICT in the schema")
            }
            Difference::Strict { table, current: true } => {
                write!(f, "the table {table} is STRICT in the database and is not STRICT in the schema")
            }
            Difference::WithoutRowid { table, current: true } => {
                write!(f, "the table {table} is WITHOUT ROWID in the database and has a rowid in the schema")
            }
            Difference::WithoutRowid { table, current: false } => {
                write!(f, "the table {table} has a rowid in the database and is WITHOUT ROWID in the schema")
            }
            Difference::ColumnMissing { table, column } => write!(f, "the table {table} has no column {column}"),
            Difference::ColumnExtra { table, column } => {
                write!(f, "the table {table} has the column {column}, which the schema does not declare")
            }
            Difference::ColumnChanged { table, column, what } => {
                write!(f, "the column {table}.{column} ")?;
                for (index, change) in what.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", and ")?;
                    }
                    write!(f, "{change}")?;
                }
                Ok(())
            }
            Difference::CheckMissing { table, check } => write!(f, "the table {table} has no check {check}, which the schema declares"),
            Difference::CheckExtra { table, check } => {
                let name = check.name.as_ref().map(|name| format!(" {name}")).unwrap_or_default();
                write!(f, "the table {table} has the check{name} {check}, which the schema does not declare")
            }
            Difference::IndexMissing { table, index } => write!(f, "the table {table} has no {index}"),
            Difference::IndexExtra { table, index } => {
                let article = if index.unique { "a" } else { "an" };
                write!(f, "the table {table} has the index {}, {article} {index}, which the schema does not declare", index.name)
            }
            Difference::SearchMissing { table, object } => write!(f, "the table {table} has no {object} of its search index"),
            Difference::SearchExtra { table, object } => {
                write!(f, "the table {table} has the {object} of a search index, which the schema does not declare")
            }
            Difference::SearchChanged { table, name, current, wanted } => {
                write!(f, "the search object {name} of the table {table} is `{current}` in the database and `{wanted}` in the schema")
            }
            Difference::ObjectExtra { object } => write!(f, "the database has {object}, which the schema does not declare"),
            Difference::ObjectMissing { object } => write!(f, "the schema declares {object}, which the database does not have"),
        }
    }
}
