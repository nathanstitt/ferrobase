//! The one search engine: SQLite FTS5 with an external-content table and three triggers (spec sections 6 and 8).
//!
//! This is the only file with the words of FTS5. The seam test of the `ferrobase` crate reads the sources for them.
use rusqlite::Connection;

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
