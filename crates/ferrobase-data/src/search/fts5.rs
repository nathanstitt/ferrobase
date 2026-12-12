//! The one search engine: SQLite FTS5 with an external-content table and three triggers (spec sections 6 and 8).
//!
//! This is the only file with the words of FTS5. The seam test of the `ferrobase` crate reads the sources for them.
use rusqlite::{Connection, OptionalExtension};

use super::{Analyzer, IndexNames, IndexObjects, Scope, SearchEngine, SearchError, SearchIndex, SearchQuery, SearchSql, Term};
use crate::database::Change;
use crate::rule::ROW_ALIAS;
use crate::scalar::Scalar;

/// The FTS5 engine. Its triggers keep the index equal to the rows, so `index` does nothing.
pub(crate) struct Fts5Engine;

/// A name in double quotes, each `"` doubled. The names come from the schema or from this file.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A text in single quotes, each `'` doubled.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn index_name(table: &str) -> String {
    format!("_{table}:fts")
}

fn tokenize(analyzer: Analyzer) -> &'static str {
    match analyzer {
        Analyzer::Words => "unicode61 remove_diacritics 2",
        Analyzer::English => "porter unicode61 remove_diacritics 2",
        Analyzer::Trigram => "trigram remove_diacritics 1",
    }
}

/// `"title", "body"` with each name after `prefix` (empty, `new.` or `old.`).
fn columns(fields: &[String], prefix: &str) -> String {
    fields.iter().map(|f| format!("{prefix}{}", ident(f))).collect::<Vec<_>>().join(", ")
}

/// One term of the MATCH text: an FTS5 string, where only `"` has a meaning (F14), then `*` for a prefix.
fn match_term(term: &Term, star: bool) -> String {
    let mut text = format!("\"{}\"", term.text.replace('"', "\"\""));
    if star && term.prefix {
        text.push('*');
    }
    text
}

/// The rowid of the structure record in the `_data` table of an index: the record that gives the levels and segments.
const STRUCTURE_ROWID: i64 = 10;
/// The most segments that FTS5 accepts in a structure record, and the most levels.
const MAX_SEGMENTS: u32 = 2000;
/// The bytes after the cookie of a structure record of version 2.
const STRUCTURE_V2: [u8; 4] = [0xFF, 0x00, 0x00, 0x01];

/// A varint of SQLite at `at`, and `at` moves past it. A byte past the end reads as 0, as in FTS5, which reads its
/// records with zeros after them.
fn varint(bytes: &[u8], at: &mut usize) -> u64 {
    let byte = |n: usize| bytes.get(*at + n).copied().unwrap_or(0);
    let mut value = 0u64;
    for n in 0..8 {
        let next = byte(n);
        value = (value << 7) | u64::from(next & 0x7F);
        if next & 0x80 == 0 {
            *at += n + 1;
            return value;
        }
    }
    value = (value << 8) | u64::from(byte(8));
    *at += 9;
    value
}

/// A varint as FTS5 reads a 32-bit one: its low 31 bits.
fn varint31(bytes: &[u8], at: &mut usize) -> u32 {
    u32::try_from(varint(bytes, at) & 0x7FFF_FFFF).unwrap_or(u32::MAX)
}

/// False when the structure record has a count that FTS5 cannot accept: more levels or segments than FTS5 keeps, or
/// a level with more segments than the record has left. FTS5 reserves memory for the segments of a level before it
/// compares their count with that of the record, so a garbage count makes its check fail with "out of memory" in
/// place of `SQLITE_CORRUPT`. Each record that FTS5 writes passes.
fn structure_counts_fit(record: &[u8]) -> bool {
    let v2 = record.get(4..8) == Some(&STRUCTURE_V2[..]);
    let mut at = if v2 { 8 } else { 4 };
    let levels = varint31(record, &mut at);
    let mut segments = varint31(record, &mut at);
    if levels > MAX_SEGMENTS || segments > MAX_SEGMENTS {
        return false;
    }
    // The write counter.
    varint(record, &mut at);
    // Each segment has its id and its first and last page; version 2 adds two origins, the tombstone pages, the
    // tombstone entries and the entries.
    let fields = if v2 { 8 } else { 3 };
    for _ in 0..levels {
        if at >= record.len() {
            return false;
        }
        let merge = varint31(record, &mut at);
        let total = varint31(record, &mut at);
        if merge > total || total > segments {
            return false;
        }
        segments -= total;
        for _ in 0..total {
            if at >= record.len() {
                return false;
            }
            for _ in 0..fields {
                varint(record, &mut at);
            }
        }
    }
    true
}

/// The MATCH text of a query (spec section 8.3).
fn match_text(index: &SearchIndex, query: &SearchQuery) -> String {
    let star = index.analyzer != Analyzer::Trigram;
    let must = query.terms.iter().map(|t| match_term(t, star)).collect::<Vec<_>>().join(" ");
    let body = if query.excluded.is_empty() {
        must
    } else {
        let not = query.excluded.iter().map(|t| match_term(t, false)).collect::<Vec<_>>().join(" OR ");
        format!("({must}) NOT ({not})")
    };
    match &query.fields {
        Some(fields) => {
            let names = fields.iter().map(|f| ident(f)).collect::<Vec<_>>().join(" ");
            format!("{{{names}}} : ({body})")
        }
        None => format!("({body})"),
    }
}

impl SearchEngine for Fts5Engine {
    fn objects(&self, table: &str, index: &SearchIndex) -> IndexObjects {
        let names = self.names(table);
        let fts = ident(&names.index);
        let t = ident(table);
        let doc = ident("_doc");
        let fields = columns(&index.fields, "");
        let new = columns(&index.fields, "new.");
        let old = columns(&index.fields, "old.");
        let mut options = format!("tokenize={}", literal(tokenize(index.analyzer)));
        if index.prefix_index && index.analyzer != Analyzer::Trigram {
            options.push_str(", prefix='2 3'");
        }
        let table_lit = literal(table);
        let [ai, ad, au] = names.triggers.each_ref().map(|n| ident(n));
        let changed = index
            .fields
            .iter()
            .map(String::as_str)
            .chain(["_doc"])
            .map(|f| format!("old.{0} IS NOT new.{0}", ident(f)))
            .collect::<Vec<_>>()
            .join(" OR ");
        let delete_old = format!("INSERT INTO {fts}({fts}, rowid, {fields}) VALUES ('delete', old.{doc}, {old});");
        let insert_new = format!("INSERT INTO {fts}(rowid, {fields}) VALUES (new.{doc}, {new});");
        let create = vec![
            format!(
                "CREATE VIRTUAL TABLE {fts} USING fts5(\n    {fields},\n    content={table_lit}, content_rowid='_doc',\n    {options}\n);"
            ),
            format!("CREATE TRIGGER {ai} AFTER INSERT ON {t} BEGIN\n    {insert_new}\nEND;"),
            format!("CREATE TRIGGER {ad} AFTER DELETE ON {t} BEGIN\n    {delete_old}\nEND;"),
            format!(
                "CREATE TRIGGER {au} AFTER UPDATE OF {fields}, {doc} ON {t}\nWHEN {changed} BEGIN\n    {delete_old}\n    {insert_new}\nEND;"
            ),
        ];
        IndexObjects { create, fill: names.fill, drop: names.drop }
    }

    fn names(&self, table: &str) -> IndexNames {
        let index = index_name(table);
        let fts = ident(&index);
        let triggers = ["ai", "ad", "au"].map(|end| format!("{index}_{end}"));
        let mut drop: Vec<String> = triggers.iter().map(|n| format!("DROP TRIGGER {};", ident(n))).collect();
        drop.push(format!("DROP TABLE {fts};"));
        // An index with external content keeps no copy of the rows: no `_content` table.
        let shadow_tables: Vec<String> = ["data", "idx", "docsize", "config"].map(|end| format!("{index}_{end}")).to_vec();
        // FTS5 opens its table (also to drop it) from the version in its config table: without that table, or with a
        // wrong version or shape in it, the virtual table cannot be dropped. A new config table with only the version
        // of a new index lets it be dropped.
        let config = ident(&format!("{index}_config"));
        let mut reset = vec![
            format!("DROP TABLE IF EXISTS {config};"),
            format!("CREATE TABLE {config}(k PRIMARY KEY, v) WITHOUT ROWID;"),
            format!("INSERT INTO {config}(k, v) VALUES ('version', 4);"),
        ];
        reset.extend(triggers.iter().map(|n| format!("DROP TRIGGER IF EXISTS {};", ident(n))));
        reset.push(format!("DROP TABLE IF EXISTS {fts};"));
        reset.extend(shadow_tables.iter().map(|n| format!("DROP TABLE IF EXISTS {};", ident(n))));
        IndexNames {
            fill: format!("INSERT INTO {fts}({fts}) VALUES ('rebuild');"),
            check: format!("INSERT INTO {fts}({fts}, rank) VALUES ('integrity-check', 1);"),
            index,
            triggers,
            drop,
            shadow_tables,
            reset,
        }
    }

    fn is_intact(&self, conn: &Connection, table: &str) -> rusqlite::Result<bool> {
        let names = self.names(table);
        let data = ident(&format!("{}_data", names.index));
        let record: Option<Vec<u8>> = conn
            .prepare_cached(&format!("SELECT block FROM {data} WHERE id = ?1"))?
            .query_row([STRUCTURE_ROWID], |row| Ok(row.get_ref(0)?.as_bytes_or_null()?.map(<[u8]>::to_vec)))
            .optional()?
            .flatten();
        if record.is_some_and(|record| !structure_counts_fit(&record)) {
            return Ok(false);
        }
        match conn.execute_batch(&names.check) {
            Ok(()) => Ok(true),
            Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::DatabaseCorrupt => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn index(&self, _conn: &Connection, _changes: &[Change]) -> Result<(), SearchError> {
        Ok(())
    }

    fn condition(&self, table: &str, index: &SearchIndex, query: &SearchQuery, scope: Scope) -> SearchSql {
        let fts = ident(&index_name(table));
        let doc = format!("{ROW_ALIAS}.{}", ident("_doc"));
        let text = match scope {
            Scope::All => format!("{doc} IN (SELECT rowid FROM {fts} WHERE {fts} MATCH ?)"),
            Scope::Ids => format!("EXISTS (SELECT 1 FROM {fts} WHERE {fts} MATCH ? AND rowid = {doc})"),
        };
        SearchSql { text, params: vec![Scalar::Text(match_text(index, query))] }
    }

    fn snippet(&self, table: &str, index: &SearchIndex, query: &SearchQuery, field: &str, tokens: u8) -> SearchSql {
        let fts = ident(&index_name(table));
        let doc = format!("{ROW_ALIAS}.{}", ident("_doc"));
        // A field outside the index gets a column number past the last one: SQLite then refuses the statement
        // ("column index out of range") in place of a snippet of another column.
        let column = index.fields.iter().position(|f| f == field).unwrap_or(index.fields.len());
        let text = format!("(SELECT snippet({fts}, {column}, char(1), char(2), '…', ?) FROM {fts} WHERE {fts} MATCH ? AND rowid = {doc})");
        SearchSql { text, params: vec![Scalar::Int(i64::from(tokens)), Scalar::Text(match_text(index, query))] }
    }
}
