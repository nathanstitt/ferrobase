//! Reads the [`Shape`] of a SQLite database.
//!
//! Most of the shape comes from the pragmas: `pragma_table_list` (tables, views, virtual tables,
//! `STRICT`, `WITHOUT ROWID`), `pragma_table_xinfo` (columns, types, `NOT NULL`, defaults, the primary
//! key, generated columns), `pragma_foreign_key_list` and `pragma_index_list` with
//! `pragma_index_xinfo`. No pragma reports `CHECK` constraints, column collations or the `WHERE` of a
//! partial index, so they come from the stored SQL in `sqlite_schema`, read with the tokenizer of
//! [`crate::lex`]: the column definitions and table constraints are the items of the outer
//! parentheses split at their commas, and each `CHECK ( ... )` group in them is one constraint.
//!
//! Decisions:
//! - Tables whose name starts with `_` (the ledgers `_meta` and `_migrations`) or `sqlite_` are not read.
//!   The shadow tables of a virtual table are not read; the virtual table is recorded as a
//!   [`SchemaObject`], as are views and triggers, also when its name starts with `_`.
//! - The virtual table and the triggers of the search index of a table that the shape reads (the names
//!   of `ferrobase_data::engine().names(table)`) are [`SearchObject`]s of that table, with their stored
//!   SQL. A virtual table with the name of an index whose table does not exist is a [`SchemaObject`].
//! - A `CHECK` belongs to a column when the only column that it names is that one, wherever it is
//!   written (on the column or as a table constraint); any other `CHECK` is a table check.
//! - A foreign key with more than one column, or a column with two foreign keys, is an error that
//!   names the table: the shape has no place for it, and dropping it would hide it.
//! - `REFERENCES t` with no column list means the primary key of `t`; `pragma_foreign_key_list` then
//!   reports no column, and the reader puts in the name of `t`'s one primary key column.
//! - A composite primary key, a `WITHOUT ROWID` table and a generated column are recorded (on the
//!   columns and the table) and compare as differences.
//! - The clauses that change what a write does are recorded as [`crate::Clause`]s on the columns:
//!   `ON CONFLICT` on a `PRIMARY KEY`, `UNIQUE` or `NOT NULL` (column or table constraint),
//!   `[NOT] DEFERRABLE [INITIALLY ...]` on a foreign key, `AUTOINCREMENT`, and a collation or `DESC`
//!   of a key of the primary key's automatic index (from `pragma_index_xinfo`). SQLite refuses
//!   `ON CONFLICT` on a column `CHECK` and takes (and ignores) it on a table `CHECK`; there it becomes
//!   part of the check's text. A foreign key's `MATCH` is not recorded: SQLite parses it and ignores it.
//! - The stored SQL is looked up by type and name: a trigger can have the name of a table.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension};

use crate::{
    lex::{self, LexError, Token, TokenKind},
    shape::{Check, Clause, Column, ConstraintKind, IndexShape, ObjectKind, Reference, SchemaObject, SearchObject, Shape, Table},
};

/// Why the shape of a database cannot be read or built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ShapeError {
    /// SQLite refused a query.
    #[error("cannot read the database schema")]
    Sqlite(#[source] rusqlite::Error),
    /// The stored SQL of a table or an index does not tokenize, or has no column list.
    #[error("cannot read the stored SQL of {object}: {message}")]
    Sql {
        /// The table or index.
        object: String,
        /// What is wrong.
        message: String,
    },
    /// A foreign key of the table has more than one column.
    #[error("the table {table} has a foreign key of more than one column, which Ferrobase does not support")]
    CompositeForeignKey {
        /// The table.
        table: String,
    },
    /// A column of the table has more than one foreign key.
    #[error("the column {table}.{column} has more than one foreign key, which Ferrobase does not support")]
    SeveralForeignKeys {
        /// The table.
        table: String,
        /// The column.
        column: String,
    },
    /// `REFERENCES t` with no column, where `t` does not exist or has no single-column primary key.
    #[error("the column {table}.{column} references {target} with no column, and {target} has no single-column primary key")]
    UnresolvedReference {
        /// The table.
        table: String,
        /// The column.
        column: String,
        /// The table that the column points to.
        target: String,
    },
    /// The canonical DDL of the schema cannot be made.
    #[error("cannot make the tables of the schema")]
    Ddl(#[source] crate::ddl::DdlError),
    /// The canonical DDL of the schema does not run.
    #[error("the canonical DDL of the table {table} does not run")]
    Build {
        /// The table.
        table: String,
        /// SQLite's error.
        #[source]
        source: rusqlite::Error,
    },
}

impl From<rusqlite::Error> for ShapeError {
    fn from(error: rusqlite::Error) -> ShapeError {
        ShapeError::Sqlite(error)
    }
}

fn ignored(name: &str) -> bool {
    name.starts_with('_') || name.starts_with("sqlite_")
}

/// Reads the shape of the `main` database of the connection.
///
/// # Errors
///
/// A query that SQLite refuses, stored SQL that does not tokenize, and a foreign key that the shape
/// cannot hold (see the module documentation).
pub fn read_shape(conn: &Connection) -> Result<Shape, ShapeError> {
    let mut shape = Shape::default();
    let listed: Vec<(String, String, bool, bool)> = conn
        .prepare("SELECT name, type, wr, strict FROM pragma_table_list WHERE schema = 'main' ORDER BY name")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut virtual_tables = Vec::new();
    for (name, kind, without_rowid, strict) in listed {
        // A search index has a name that starts with `_`; it is read after the tables (below).
        if kind == "virtual" && !name.starts_with("sqlite_") {
            virtual_tables.push(name);
            continue;
        }
        if ignored(&name) {
            continue;
        }
        match kind.as_str() {
            "table" => {
                let table = read_table(conn, &name, strict, without_rowid)?;
                shape.tables.insert(name, table);
            }
            "view" => shape.objects.push(SchemaObject { kind: ObjectKind::View, table: name.clone(), name }),
            // A shadow table belongs to a virtual table, which is recorded.
            _ => {}
        }
    }
    let engine = ferrobase_data::engine();
    let index_tables: BTreeMap<String, String> = shape.tables.keys().map(|table| (engine.names(table).index, table.clone())).collect();
    for name in virtual_tables {
        match index_tables.get(&name) {
            Some(table) => {
                let object = search_object(conn, ObjectKind::VirtualTable, name)?;
                if let Some(entry) = shape.tables.get_mut(table) {
                    entry.search.push(object);
                }
            }
            None => shape.objects.push(SchemaObject { kind: ObjectKind::VirtualTable, table: name.clone(), name }),
        }
    }
    let triggers: Vec<(String, String)> = conn
        .prepare("SELECT name, tbl_name FROM sqlite_schema WHERE type = 'trigger'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (name, table) in triggers {
        match shape.tables.get_mut(&table) {
            Some(entry) if engine.names(&table).triggers.contains(&name) => {
                entry.search.push(search_object(conn, ObjectKind::Trigger, name)?);
            }
            _ => shape.objects.push(SchemaObject { kind: ObjectKind::Trigger, name, table }),
        }
    }
    for table in shape.tables.values_mut() {
        table.search.sort();
    }
    shape.objects.sort();
    let indexes: usize = shape.tables.values().map(|table| table.indexes.len()).sum();
    tracing::debug!(tables = shape.tables.len(), indexes, "read the database shape");
    Ok(shape)
}

/// The stored SQL of the table or index (`kind`) with this name. A trigger can have the name of a
/// table, so the type is part of the lookup.
fn stored_sql(conn: &Connection, kind: &str, name: &str) -> Result<Option<String>, ShapeError> {
    Ok(conn.query_row("SELECT sql FROM sqlite_schema WHERE type = ?1 AND name = ?2", [kind, name], |r| r.get(0)).optional()?.flatten())
}

/// A search object with its stored SQL and the normal form of that SQL. A virtual table is stored with the type `table`.
fn search_object(conn: &Connection, kind: ObjectKind, name: String) -> Result<SearchObject, ShapeError> {
    let (stored_kind, object) = match kind {
        ObjectKind::Trigger => ("trigger", format!("the trigger {name}")),
        _ => ("table", format!("the virtual table {name}")),
    };
    let sql = stored_sql(conn, stored_kind, &name)?
        .ok_or_else(|| ShapeError::Sql { object: object.clone(), message: "it has no stored SQL".to_string() })?;
    let normal = lex::normalize(&sql).map_err(|e| sql_error(&object, &e))?;
    Ok(SearchObject { kind, name, sql, normal })
}

fn sql_error(object: &str, error: &LexError) -> ShapeError {
    ShapeError::Sql { object: object.to_string(), message: error.to_string() }
}

fn read_table(conn: &Connection, name: &str, strict: bool, without_rowid: bool) -> Result<Table, ShapeError> {
    let object = format!("the table {name}");
    let sql = stored_sql(conn, "table", name)?.unwrap_or_default();
    let parsed = parse_create_table(&sql).map_err(|message| ShapeError::Sql { object: object.clone(), message })?;

    let mut columns: Vec<Column> = conn
        .prepare("SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1) ORDER BY cid")?
        .query_map([name], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?
        .map(|row| {
            let (column, sql_type, not_null, default, pk, hidden) = row?;
            let sql_type = match sql_type.to_ascii_uppercase().as_str() {
                "INT" => "INTEGER".to_string(),
                other => other.to_string(),
            };
            let default = default.map(|text| lex::normalize(&text)).transpose().map_err(|e| sql_error(&object, &e))?;
            let collation = parsed.collations.iter().find(|(c, _)| c.eq_ignore_ascii_case(&column)).map(|(_, coll)| coll.clone());
            Ok(Column {
                name: column,
                sql_type,
                not_null,
                default,
                primary_key: pk > 0,
                references: None,
                check: None,
                collation,
                generated: matches!(hidden, 2 | 3),
                clauses: BTreeSet::new(),
            })
        })
        .collect::<Result<_, ShapeError>>()?;

    read_foreign_keys(conn, name, &mut columns)?;
    let (indexes, key_clauses) = read_indexes(conn, name)?;
    for (target, clause) in parsed.clauses.into_iter().chain(key_clauses) {
        let column = columns.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&target)).ok_or_else(|| ShapeError::Sql {
            object: object.clone(),
            message: format!("a constraint names the column {target}, which the table does not have"),
        })?;
        column.clauses.insert(clause);
    }

    let mut by_column: BTreeMap<usize, Vec<Check>> = BTreeMap::new();
    let mut checks = BTreeSet::new();
    for raw in parsed.checks {
        let named: BTreeSet<usize> =
            raw.mentions.iter().filter_map(|mention| columns.iter().position(|c| c.name.eq_ignore_ascii_case(mention))).collect();
        let check = Check { text: raw.text, name: raw.name };
        match named.iter().copied().collect::<Vec<_>>()[..] {
            [only] => by_column.entry(only).or_default().push(check),
            _ => {
                checks.insert(check);
            }
        }
    }
    for (index, mut list) in by_column {
        list.sort();
        columns[index].check = Some(if let [one] = &list[..] {
            one.clone()
        } else {
            let text = list.iter().map(|c| format!("({})", c.text)).collect::<Vec<_>>().join(" AND ");
            let names: Vec<&str> = list.iter().filter_map(|c| c.name.as_deref()).collect();
            Check { text, name: (!names.is_empty()).then(|| names.join(", ")) }
        });
    }

    Ok(Table { columns, indexes, checks, strict, without_rowid, search: Vec::new() })
}

fn read_foreign_keys(conn: &Connection, table: &str, columns: &mut [Column]) -> Result<(), ShapeError> {
    type Row = (i64, String, String, Option<String>, String, String);
    let rows: Vec<Row> = conn
        .prepare("SELECT id, \"table\", \"from\", \"to\", on_update, on_delete FROM pragma_foreign_key_list(?1) ORDER BY id, seq")?
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<Result<_, _>>()?;
    let mut per_key: BTreeMap<i64, Vec<Row>> = BTreeMap::new();
    for row in rows {
        per_key.entry(row.0).or_default().push(row);
    }
    for (_, mut key) in per_key {
        if key.len() != 1 {
            return Err(ShapeError::CompositeForeignKey { table: table.to_string() });
        }
        let (_, target, from, to, on_update, on_delete) = key.remove(0);
        let to = match to {
            Some(to) => to,
            None => primary_key_column(conn, &target)?.ok_or_else(|| ShapeError::UnresolvedReference {
                table: table.to_string(),
                column: from.clone(),
                target: target.clone(),
            })?,
        };
        let Some(column) = columns.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&from)) else {
            // SQLite refuses this at CREATE time; an error, not a skip, if it ever reports one.
            return Err(ShapeError::Sql {
                object: format!("the table {table}"),
                message: format!("a foreign key names the column {from}, which the table does not have"),
            });
        };
        if column.references.is_some() {
            return Err(ShapeError::SeveralForeignKeys { table: table.to_string(), column: column.name.clone() });
        }
        column.references = Some(Reference { table: target, column: to, on_delete, on_update });
    }
    Ok(())
}

/// The one primary key column of `table`, or `None` when the table does not exist or its key has
/// another number of columns.
fn primary_key_column(conn: &Connection, table: &str) -> Result<Option<String>, ShapeError> {
    let keys: Vec<String> =
        conn.prepare("SELECT name FROM pragma_table_info(?1) WHERE pk > 0")?.query_map([table], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(match <[String; 1]>::try_from(keys) {
        Ok([key]) => Some(key),
        Err(_) => None,
    })
}

/// The indexes of the table, and the collation or `DESC` of each key of the primary key's automatic
/// index as a clause on that column (that index is not an `IndexShape`: the key is a column property).
fn read_indexes(conn: &Connection, table: &str) -> Result<(Vec<IndexShape>, Vec<ColumnClause>), ShapeError> {
    let listed: Vec<(String, bool, String, bool)> = conn
        .prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1)")?
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut indexes = Vec::new();
    let mut key_clauses = Vec::new();
    for (name, unique, origin, partial) in listed {
        let keys: Vec<(i64, Option<String>, bool, String)> = conn
            .prepare("SELECT cid, name, \"desc\", coll FROM pragma_index_xinfo(?1) WHERE key = 1 ORDER BY seqno")?
            .query_map([&name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        if origin == "pk" {
            for (_, column, desc, coll) in &keys {
                let Some(column) = column else { continue };
                if !coll.eq_ignore_ascii_case("BINARY") {
                    let text = format!("COLLATE {}", coll.to_ascii_uppercase());
                    key_clauses.push((column.clone(), Clause { constraint: ConstraintKind::PrimaryKey, text }));
                }
                if *desc {
                    key_clauses.push((column.clone(), Clause { constraint: ConstraintKind::PrimaryKey, text: "DESC".into() }));
                }
            }
            continue;
        }
        let plain = keys.iter().all(|(cid, _, desc, coll)| *cid >= 0 && !desc && coll.eq_ignore_ascii_case("BINARY"));
        let columns: Vec<String> =
            keys.iter().map(|(_, column, _, _)| column.clone().unwrap_or_else(|| "<expression>".to_string())).collect();
        let sql = stored_sql(conn, "index", &name)?;
        let object = format!("the index {name}");
        let parsed = sql.as_deref().map(parse_create_index).transpose().map_err(|message| ShapeError::Sql { object, message })?;
        // Each column key from the pragma (with a collation that is not BINARY, also one that the
        // column gives, and DESC); each expression key as the index's SQL writes it.
        let key_texts: Vec<String> = parsed.as_ref().map(|(keys, _)| keys.clone()).unwrap_or_default();
        let special = (!plain).then(|| {
            keys.iter()
                .enumerate()
                .map(|(position, (_, column, desc, coll))| match column {
                    None => key_texts.get(position).cloned().unwrap_or_else(|| "<expression>".to_string()),
                    Some(column) => {
                        let mut key = crate::sql::ident(column);
                        if !coll.eq_ignore_ascii_case("BINARY") {
                            key.push_str(&format!(" COLLATE {}", coll.to_ascii_uppercase()));
                        }
                        if *desc {
                            key.push_str(" DESC");
                        }
                        key
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        });
        let partial = if partial { parsed.and_then(|(_, condition)| condition) } else { None };
        indexes.push(IndexShape { name, columns, unique, partial, special });
    }
    indexes.sort_by(|a, b| a.cmp(b).then_with(|| a.name.cmp(&b.name)));
    Ok((indexes, key_clauses))
}

/// A `CHECK` found in the stored SQL: its normalized text, its name, and the names it mentions.
struct RawCheck {
    text: String,
    name: Option<String>,
    mentions: Vec<String>,
}

/// A clause and the name of the column that it is on.
type ColumnClause = (String, Clause);

/// What the pragmas do not report about a table.
struct ParsedTable {
    checks: Vec<RawCheck>,
    /// Column name and collation (upper case), for each column with a `COLLATE` other than `BINARY`.
    collations: Vec<(String, String)>,
    /// Column name and clause, for each clause of a constraint on that column (see `Column::clauses`).
    clauses: Vec<ColumnClause>,
}

const TABLE_CONSTRAINTS: [&str; 5] = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"];

/// The upper-case text of the words `from..to` of `item`, joined by spaces.
fn words(item: &[Token<'_>], from: usize, to: usize) -> String {
    item[from..to].iter().map(|t| t.text.to_ascii_uppercase()).collect::<Vec<_>>().join(" ")
}

/// Reads one column definition or table constraint. A column constraint keyword (`PRIMARY`,
/// `UNIQUE`, `NOT NULL`, `REFERENCES`/`FOREIGN`) sets the constraint that a following `ON CONFLICT`,
/// `DEFERRABLE` or `AUTOINCREMENT` is on. A table constraint's clauses go to the columns of its
/// first parenthesized list; a table `CHECK`'s `ON CONFLICT` becomes part of the check's text.
fn parse_item(item: &[Token<'_>], parsed: &mut ParsedTable) -> Result<(), String> {
    let Some(first) = item.first() else { return Ok(()) };
    let is_constraint = TABLE_CONSTRAINTS.iter().any(|k| first.is_word(k));
    let column = (!is_constraint).then(|| first.name()).flatten();
    let mut targets: Vec<String> = column.iter().cloned().collect();
    let mut kind: Option<ConstraintKind> = None;
    let mut clauses: Vec<Clause> = Vec::new();
    let mut i = usize::from(!is_constraint);
    while i < item.len() {
        let token = item[i];
        let next_is = |offset: usize, word: &str| item.get(i + offset).is_some_and(|t| t.is_word(word));
        if token.kind == TokenKind::LParen {
            let end = lex::closing(item, i).ok_or("unbalanced parentheses")?;
            if is_constraint && targets.is_empty() && kind.is_some() {
                targets = split_items(&item[i + 1..end]).into_iter().filter_map(|key| key.first().and_then(Token::name)).collect();
            }
            i = end + 1;
            continue;
        }
        if token.is_word("CHECK") && item.get(i + 1).is_some_and(|t| t.kind == TokenKind::LParen) {
            let end = lex::closing(item, i + 1).ok_or("a CHECK has no end")?;
            let inner = &item[i + 2..end];
            let name = (i >= 2 && item[i - 2].is_word("CONSTRAINT")).then(|| item[i - 1].name()).flatten();
            let mut text = lex::normalize_tokens(inner);
            i = end + 1;
            if item.get(i).is_some_and(|t| t.is_word("ON")) && item.get(i + 1).is_some_and(|t| t.is_word("CONFLICT")) && i + 2 < item.len()
            {
                text = format!("{text} {}", words(item, i, i + 3));
                i += 3;
            }
            parsed.checks.push(RawCheck { text, name, mentions: lex::identifiers(inner) });
            kind = None;
            continue;
        }
        if token.is_word("PRIMARY") {
            kind = Some(ConstraintKind::PrimaryKey);
        } else if token.is_word("UNIQUE") {
            kind = Some(ConstraintKind::Unique);
        } else if token.is_word("REFERENCES") || token.is_word("FOREIGN") {
            kind = Some(ConstraintKind::ForeignKey);
        } else if token.is_word("NOT") && next_is(1, "NULL") {
            kind = Some(ConstraintKind::NotNull);
            i += 2;
            continue;
        } else if token.is_word("DEFERRABLE") || (token.is_word("NOT") && next_is(1, "DEFERRABLE")) {
            let mut end = i + if token.is_word("NOT") { 2 } else { 1 };
            if item.get(end).is_some_and(|t| t.is_word("INITIALLY")) && end + 1 < item.len() {
                end += 2;
            }
            clauses.push(Clause { constraint: ConstraintKind::ForeignKey, text: words(item, i, end) });
            i = end;
            continue;
        } else if token.is_word("AUTOINCREMENT") {
            clauses.push(Clause { constraint: ConstraintKind::PrimaryKey, text: "AUTOINCREMENT".into() });
        } else if token.is_word("ON") && next_is(1, "CONFLICT") && i + 2 < item.len() {
            let constraint = kind.ok_or_else(|| format!("ON CONFLICT on no constraint in {}", words(item, 0, item.len())))?;
            clauses.push(Clause { constraint, text: words(item, i, i + 3) });
            i += 3;
            continue;
        } else if token.is_word("COLLATE") {
            if let (Some(column), Some(collation)) = (&column, item.get(i + 1).and_then(Token::name))
                && !collation.eq_ignore_ascii_case("BINARY")
            {
                parsed.collations.push((column.clone(), collation.to_ascii_uppercase()));
            }
        } else if ["DEFAULT", "GENERATED", "AS", "CONSTRAINT", "NULL"].iter().any(|k| token.is_word(k)) {
            kind = None;
        }
        i += 1;
    }
    if !clauses.is_empty() && targets.is_empty() {
        return Err(format!("a constraint with a clause names no column: {}", words(item, 0, item.len())));
    }
    for target in &targets {
        parsed.clauses.extend(clauses.iter().map(|clause| (target.clone(), clause.clone())));
    }
    Ok(())
}

fn parse_create_table(sql: &str) -> Result<ParsedTable, String> {
    let tokens = lex::tokenize(sql).map_err(|e| e.to_string())?;
    let open = tokens.iter().position(|t| t.kind == TokenKind::LParen).ok_or("no column list")?;
    let close = lex::closing(&tokens, open).ok_or("the column list has no end")?;
    let mut parsed = ParsedTable { checks: Vec::new(), collations: Vec::new(), clauses: Vec::new() };
    for item in split_items(&tokens[open + 1..close]) {
        parse_item(item, &mut parsed)?;
    }
    Ok(parsed)
}

/// The items of a list: the tokens between the commas that are not inside parentheses.
fn split_items<'t, 'a>(tokens: &'t [Token<'a>]) -> Vec<&'t [Token<'a>]> {
    let mut items = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (index, token) in tokens.iter().enumerate() {
        match token.kind {
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => depth = depth.saturating_sub(1),
            TokenKind::Comma if depth == 0 => {
                items.push(&tokens[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    items.push(&tokens[start..]);
    items
}

/// The keys and the `WHERE` condition of a `CREATE INDEX`, normalized.
fn parse_create_index(sql: &str) -> Result<(Vec<String>, Option<String>), String> {
    let tokens = lex::tokenize(sql).map_err(|e| e.to_string())?;
    let open = tokens.iter().position(|t| t.kind == TokenKind::LParen).ok_or("no key list")?;
    let close = lex::closing(&tokens, open).ok_or("the key list has no end")?;
    let keys = split_items(&tokens[open + 1..close]).into_iter().map(lex::normalize_tokens).collect();
    let rest = &tokens[close + 1..];
    let condition = rest.iter().position(|t| t.is_word("WHERE")).map(|at| {
        let mut condition = &rest[at + 1..];
        while condition.last().is_some_and(|t| t.kind == TokenKind::Semicolon) {
            condition = &condition[..condition.len() - 1];
        }
        lex::normalize_tokens(condition)
    });
    Ok((keys, condition))
}
