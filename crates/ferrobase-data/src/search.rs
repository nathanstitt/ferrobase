//! Full-text search (part 1d).
//!
//! A collection with a search index has an FTS5 table and three triggers that keep it equal to the rows.
//! An `INSERT OR REPLACE` that removes a row runs the delete trigger only when `recursive_triggers` is on, so
//! each connection that writes rows sets [`WRITER_PRAGMAS`].
mod fts5;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Deserializer};

use crate::database::Change;
use crate::names::CollectionName;
use crate::scalar::Scalar;
use crate::schema::{Collection, Field, FieldType};

/// SQL text and the values that it binds, in the order of its `?` marks.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchSql {
    /// The SQL text. It holds no value of a user.
    pub text: String,
    /// The bound values.
    pub params: Vec<Scalar>,
}

/// The rows that a search condition is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// All rows: the index gives the rows.
    All,
    /// Given ids: each row asks the index.
    Ids,
}

/// The statements of the index of a table, each with its `;`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexObjects {
    /// The statements that make the index and the objects that keep it equal to the rows.
    pub create: Vec<String>,
    /// The statement that fills the index from the rows.
    pub fill: String,
    /// The statements that remove the index and its objects.
    pub drop: Vec<String>,
}

/// What depends on the table name only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexNames {
    /// The name of the index.
    pub index: String,
    /// The names of the insert, delete and update triggers.
    pub triggers: [String; 3],
    /// The statement that fills the index from the rows.
    pub fill: String,
    /// The statement that fails when the index differs from the rows.
    pub check: String,
    /// The statements that remove the index and its objects.
    pub drop: Vec<String>,
    /// The tables in which the engine keeps the index. `data reindex` reports a missing one.
    pub shadow_tables: Vec<String>,
    /// The statements that remove every object of the index, also when some are missing or damaged: `data reindex`
    /// runs them before it makes the objects again.
    pub reset: Vec<String>,
}

/// The interface of a search engine (spec section 12). Only the engine's file knows the words of the engine.
pub trait SearchEngine: Send + Sync {
    /// The SQL objects of the index of a table, for the generator: create, fill, drop.
    fn objects(&self, table: &str, index: &SearchIndex) -> IndexObjects;
    /// What depends on the table name only: the names of the index and of its triggers, and the statements that
    /// fill, check and drop the index. For the shape reader, for the down of a migration, and for `data reindex`.
    fn names(&self, table: &str) -> IndexNames;
    /// False when the index of `table` differs from its rows, also when its bytes are garbage: SQLite's
    /// `SQLITE_CORRUPT` (also its extended code `SQLITE_CORRUPT_VTAB`) is `false`. Writes nothing.
    ///
    /// # Errors
    ///
    /// The check fails for another reason, for example when `table` has no index.
    fn is_intact(&self, conn: &Connection, table: &str) -> rusqlite::Result<bool>;
    /// "Index" and "remove", for an engine that does not keep its index with triggers: the changes of the
    /// collections that have an index, in the write transaction, after the last op. Part 1d has no call of it.
    ///
    /// # Errors
    ///
    /// [`SearchError::Engine`] when the engine cannot write its index.
    fn index(&self, conn: &Connection, changes: &[Change]) -> Result<(), SearchError>;
    /// The condition "the row matches" over the row alias `r`, for all rows or for given ids. The query must
    /// have a term ([`SearchQuery::has_term`]).
    fn condition(&self, table: &str, index: &SearchIndex, query: &SearchQuery, scope: Scope) -> SearchSql;
    /// The expression of a snippet of `field` (a field of the index) of the row `r`, of at most `tokens` tokens.
    fn snippet(&self, table: &str, index: &SearchIndex, query: &SearchQuery, field: &str, tokens: u8) -> SearchSql;
}

/// The engine of this server.
#[must_use]
pub fn engine() -> &'static dyn SearchEngine {
    &fts5::Fts5Engine
}

/// How the index splits a text into terms (spec section 6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Analyzer {
    /// Words of letters and digits; case and diacritics are folded.
    Words,
    /// As `Words`, and each English word is reduced to its stem (`foxes` finds `fox`).
    English,
    /// Each sequence of three characters, so a term finds any substring of three or more characters.
    Trigram,
}

impl Analyzer {
    /// The name of the analyzer in a schema: `words`, `english` or `trigram`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Analyzer::Words => "words",
            Analyzer::English => "english",
            Analyzer::Trigram => "trigram",
        }
    }

    /// The analyzer with this name, or `None` for a name that is not one of the three.
    #[must_use]
    pub fn parse(name: &str) -> Option<Analyzer> {
        match name {
            "words" => Some(Analyzer::Words),
            "english" => Some(Analyzer::English),
            "trigram" => Some(Analyzer::Trigram),
            _ => None,
        }
    }
}

/// The search index of a collection: the `text` fields that a user can search, in the order of the
/// declaration, the analyzer, and whether the index also holds the prefixes of 2 and 3 characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndex {
    /// The indexed fields.
    pub fields: Vec<String>,
    /// How the text is split into terms.
    pub analyzer: Analyzer,
    /// True when the index holds the prefixes of 2 and 3 characters (not for `Trigram`).
    pub prefix_index: bool,
}

impl SearchIndex {
    /// The checks of spec section 5.2 against the fields of the collection: the field with the problem (when
    /// one has it), and the message.
    pub(crate) fn check(&self, fields: &BTreeMap<String, Field>) -> Result<(), (Option<String>, String)> {
        if self.fields.is_empty() {
            return Err((None, "a search index needs at least one field".into()));
        }
        if self.fields.len() > MAX_SEARCH_FIELDS {
            return Err((None, format!("a search index has at most {MAX_SEARCH_FIELDS} fields")));
        }
        let mut seen = BTreeSet::new();
        for name in &self.fields {
            let problem = |message: String| Err((Some(name.clone()), message));
            if name == "id" {
                return problem("a search index cannot hold id".into());
            }
            let Some(field) = fields.get(name) else {
                return problem("a search index names a field that does not exist".into());
            };
            if field.field_type != FieldType::Text {
                return problem(format!("a search index holds only text fields; this field is of type {}", field.field_type.name()));
            }
            if !seen.insert(name.as_str()) {
                return problem("a search index names the field more than once".into());
            }
            // A match on a hidden field would tell the user what the field holds.
            if field.read.is_some() {
                return problem(format!(
                    "the search index holds the field \"{name}\", which has a read rule; a search index cannot hold one"
                ));
            }
        }
        Ok(())
    }
}

/// The most fields of a search index.
pub const MAX_SEARCH_FIELDS: usize = 8;
/// The most bytes of UTF-8 in the text of a search.
pub const MAX_SEARCH_TEXT_BYTES: usize = 256;
/// The most pieces (terms and excluded terms together) in the text of a search.
pub const MAX_SEARCH_TERMS: usize = 16;
/// The fewest characters of a prefix term.
pub const MIN_PREFIX_CHARS: usize = 2;
/// The most snippets of a search.
pub const MAX_SNIPPETS: usize = 2;
/// The most tokens of a snippet (the limit of the engine).
pub const MAX_SNIPPET_TOKENS: u8 = 64;

/// One term of a search: a part of the user's text, and whether it is a prefix.
#[derive(Clone, PartialEq, Eq)]
pub struct Term {
    /// The text of the term, as the user typed it. It is not empty and holds no double quote.
    pub text: String,
    /// True when the term also finds the words that start with it.
    pub prefix: bool,
}

/// Shows the number of characters only: a `Debug` output holds no search text.
impl fmt::Debug for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Term").field("chars", &self.text.chars().count()).field("prefix", &self.prefix).finish()
    }
}

/// The result of the reading of a search text (spec section 8.2). It has nothing of the search engine in it.
#[derive(Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// The terms that a row must hold, in the order of the text.
    pub terms: Vec<Term>,
    /// The terms that a row must not hold, in the order of the text. None is a prefix.
    pub excluded: Vec<Term>,
    /// The fields to search, or `None` for each field of the index.
    pub fields: Option<Vec<String>>,
}

/// Shows the numbers only: a `Debug` output holds no search text.
impl fmt::Debug for SearchQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchQuery")
            .field("terms", &self.terms.len())
            .field("excluded", &self.excluded.len())
            .field("fields", &self.fields.as_ref().map(Vec::len))
            .finish()
    }
}

impl SearchQuery {
    /// False when the query has no term (only excluded terms, or nothing): it matches no row, and no statement runs for it.
    #[must_use]
    pub fn has_term(&self) -> bool {
        !self.terms.is_empty()
    }
}

/// Why a search is refused. No message holds the search text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SearchError {
    /// The collection declares no search.
    #[error("the collection \"{collection}\" has no search index")]
    NoIndex {
        /// The name of the collection.
        collection: String,
    },
    /// The text has more than [`MAX_SEARCH_TEXT_BYTES`] bytes.
    #[error("the search text is longer than {limit} bytes")]
    TextTooLong {
        /// [`MAX_SEARCH_TEXT_BYTES`].
        limit: usize,
    },
    /// The text holds U+0000.
    #[error("the search text holds a NUL character")]
    Nul,
    /// The text has more than [`MAX_SEARCH_TERMS`] pieces.
    #[error("the search text has more than {limit} terms")]
    TooManyTerms {
        /// [`MAX_SEARCH_TERMS`].
        limit: usize,
    },
    /// A field of the search is not a field of the index.
    #[error("\"{field}\" is not a field of the search index")]
    UnknownField {
        /// The name that the request gave.
        field: String,
    },
    /// A field of the search is given two or more times.
    #[error("the field \"{field}\" is given more than once")]
    DuplicateField {
        /// The name of the field.
        field: String,
    },
    /// The list of fields is empty.
    #[error("fields cannot be empty; leave the key out to search every field of the index")]
    NoFields,
    /// The search asks for more than [`MAX_SNIPPETS`] snippets.
    #[error("a search has at most {limit} snippets")]
    TooManySnippets {
        /// [`MAX_SNIPPETS`].
        limit: usize,
    },
    /// A snippet asks for 0 tokens or for more than [`MAX_SNIPPET_TOKENS`].
    #[error("the snippet of \"{field}\" asks for {tokens} tokens; the range is 1 to {max}")]
    SnippetTokens {
        /// The field of the snippet.
        field: String,
        /// The number of tokens that the request gave.
        tokens: u32,
        /// [`MAX_SNIPPET_TOKENS`].
        max: u8,
    },
    /// The request has a shape that a search cannot have; the message tells which.
    #[error("{0}")]
    Shape(&'static str),
    /// The search engine failed; the message holds no search text.
    #[error("the search engine failed: {0}")]
    Engine(String),
}

/// Reads the text that a user typed (spec section 8.2). `fields` of the result is `None`.
///
/// Each text of at most [`MAX_SEARCH_TEXT_BYTES`] bytes with no NUL and at most [`MAX_SEARCH_TERMS`] pieces
/// is valid: there are no operators, and no piece is dropped because of its characters (the engine decides
/// what a term with no token does).
///
/// # Errors
///
/// [`SearchError::TextTooLong`], [`SearchError::Nul`] or [`SearchError::TooManyTerms`].
pub fn read_text(text: &str, prefix: bool) -> Result<SearchQuery, SearchError> {
    read_pieces(text, prefix).map(|(query, _)| query)
}

/// [`read_text`], and each piece in the order of the text, with `true` for an excluded piece.
fn read_pieces(text: &str, prefix: bool) -> Result<(SearchQuery, Vec<(bool, String)>), SearchError> {
    if text.len() > MAX_SEARCH_TEXT_BYTES {
        return Err(SearchError::TextTooLong { limit: MAX_SEARCH_TEXT_BYTES });
    }
    if text.contains('\0') {
        return Err(SearchError::Nul);
    }
    let mut query = SearchQuery { terms: Vec::new(), excluded: Vec::new(), fields: None };
    let mut order = Vec::new();
    let mut pieces = 0;
    let mut last_is_excluded = false;
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(first) = chars.next() else { break };
        // A `-` alone is a term; a `-` before any other character that is not white space excludes the piece after it.
        let excluded = first == '-' && chars.peek().is_some_and(|c| !c.is_whitespace());
        let head = if excluded { chars.next() } else { Some(first) };
        let Some(head) = head else { break };
        let piece: String = if head == '"' {
            chars.by_ref().take_while(|&c| c != '"').collect()
        } else {
            let mut piece = String::from(head);
            while let Some(c) = chars.next_if(|&c| !c.is_whitespace() && c != '"') {
                piece.push(c);
            }
            piece
        };
        if piece.is_empty() {
            continue;
        }
        pieces += 1;
        if pieces > MAX_SEARCH_TERMS {
            return Err(SearchError::TooManyTerms { limit: MAX_SEARCH_TERMS });
        }
        last_is_excluded = excluded;
        order.push((excluded, piece.clone()));
        let term = Term { text: piece, prefix: false };
        if excluded {
            query.excluded.push(term);
        } else {
            query.terms.push(term);
        }
    }
    let open_end = text.chars().next_back().is_some_and(|c| !c.is_whitespace() && c != '"');
    if prefix
        && open_end
        && !last_is_excluded
        && let Some(last) = query.terms.last_mut()
    {
        last.prefix = last_token_chars(&last.text) >= MIN_PREFIX_CHARS;
    }
    Ok((query, order))
}

/// The number of letters and digits in the last token of a piece: the engine puts the `*` of a prefix on the
/// last token that the analyzer makes (`"!a"*` reads as `a*`). A token is a run of letters and digits; the
/// characters after the last token are skipped.
fn last_token_chars(piece: &str) -> usize {
    piece.chars().rev().skip_while(|c| !c.is_alphanumeric()).take_while(|c| c.is_alphanumeric()).count()
}

/// The budget of one answer of a search (spec section 8.7), in operations of SQLite's progress handler.
pub const MAX_SEARCH_OPS: u64 = 5_000_000;
/// The progress handler runs after each this many operations. An answer reads at most its budget plus this for each
/// statement that runs in it (spec 8.7: SQLite keeps the step count of a statement across runs).
pub const SEARCH_OPS_INTERVAL: u64 = 1_000;

/// The fewest characters of a term that the `trigram` analyzer reads: a shorter term is ignored (F25).
const TRIGRAM_MIN_CHARS: usize = 3;

/// One snippet of a `sub`: the wire form.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnippetSpec {
    /// A field of the search index.
    pub field: String,
    /// The most tokens of the snippet: 1 to [`MAX_SNIPPET_TOKENS`].
    pub tokens: u32,
}

/// Shows the field and the number of tokens: neither is a search text.
impl fmt::Debug for SnippetSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnippetSpec").field("field", &self.field).field("tokens", &self.tokens).finish()
    }
}

/// The `search` member of a `sub`: the wire form (spec section 8.1). Its `Debug` prints no text.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchSpec {
    /// The text that the user typed.
    pub text: String,
    /// True when the last term is a prefix (spec 8.2).
    #[serde(default)]
    pub prefix: bool,
    /// The fields to search, or `None` for each field of the index. An explicit `null` is refused.
    #[serde(default, deserialize_with = "present")]
    pub fields: Option<Vec<String>>,
    /// The snippets to give with each row. An explicit `null` is refused.
    #[serde(default, deserialize_with = "present")]
    pub snippets: Option<Vec<SnippetSpec>>,
}

/// A key that is present is `Some`: `null` is not a list, so it is refused.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Shows the length of the text and the counts: a `Debug` output holds no search text.
impl fmt::Debug for SearchSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchSpec")
            .field("bytes", &self.text.len())
            .field("prefix", &self.prefix)
            .field("fields", &self.fields)
            .field("snippets", &self.snippets)
            .finish()
    }
}

/// A search that passed [`Collection::checked_search`]. Only that function makes one. Its `Debug` prints counts only.
#[derive(Clone, PartialEq)]
pub struct CheckedSearch {
    query: SearchQuery,
    snippets: Vec<(String, u8)>,
    ignored: Vec<String>,
    /// The terms that the analyzer reads: the terms less the ignored ones.
    read_terms: usize,
}

impl fmt::Debug for CheckedSearch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckedSearch")
            .field("query", &self.query)
            .field("snippets", &self.snippets.len())
            .field("ignored", &self.ignored.len())
            .finish()
    }
}

impl CheckedSearch {
    /// False when the search has no term that the analyzer reads: it matches no row, and no statement runs for it.
    #[must_use]
    pub fn has_term(&self) -> bool {
        self.read_terms > 0
    }

    /// The number of terms (not excluded terms) of the text.
    #[must_use]
    pub fn terms(&self) -> usize {
        self.query.terms.len()
    }

    /// The number of snippets.
    #[must_use]
    pub fn snippets(&self) -> usize {
        self.snippets.len()
    }

    /// The terms and excluded terms that the analyzer ignores (spec 8.2, decision 30): with `Analyzer::Trigram`,
    /// each of 1 or 2 characters (`chars().count()`), in the order of the text; empty for the other analyzers.
    #[must_use]
    pub fn ignored(&self) -> &[String] {
        &self.ignored
    }

    /// The query, with the fields of the request.
    pub(crate) fn query(&self) -> &SearchQuery {
        &self.query
    }

    /// The snippets: each field and its tokens.
    pub(crate) fn snippet_fields(&self) -> &[(String, u8)] {
        &self.snippets
    }
}

impl Collection {
    /// Section 8.1 and 8.2, in this order: `NoIndex`; `TextTooLong`, `Nul`, `TooManyTerms` (`read_text`); `NoFields`, `UnknownField`,
    /// `DuplicateField` for `fields`; `TooManySnippets`, `UnknownField`, `DuplicateField`, `SnippetTokens` for `snippets`.
    ///
    /// # Errors
    ///
    /// The first [`SearchError`] of the list.
    pub fn checked_search(&self, name: &CollectionName, spec: &SearchSpec) -> Result<CheckedSearch, SearchError> {
        let index = self.search.as_ref().ok_or_else(|| SearchError::NoIndex { collection: name.to_string() })?;
        let (mut query, pieces) = read_pieces(&spec.text, spec.prefix)?;
        let in_index = |field: &str| index.fields.iter().any(|f| f == field);
        if let Some(fields) = &spec.fields {
            if fields.is_empty() {
                return Err(SearchError::NoFields);
            }
            check_names(fields.iter().map(String::as_str), in_index)?;
            query.fields = Some(fields.clone());
        }
        let mut snippets = Vec::new();
        if let Some(asked) = &spec.snippets {
            if asked.len() > MAX_SNIPPETS {
                return Err(SearchError::TooManySnippets { limit: MAX_SNIPPETS });
            }
            check_names(asked.iter().map(|s| s.field.as_str()), in_index)?;
            for SnippetSpec { field, tokens } in asked {
                let fits = u8::try_from(*tokens).ok().filter(|t| (1..=MAX_SNIPPET_TOKENS).contains(t));
                let Some(tokens) = fits else {
                    return Err(SearchError::SnippetTokens { field: field.clone(), tokens: *tokens, max: MAX_SNIPPET_TOKENS });
                };
                snippets.push((field.clone(), tokens));
            }
        }
        let short = |text: &str| index.analyzer == Analyzer::Trigram && text.chars().count() < TRIGRAM_MIN_CHARS;
        let ignored: Vec<String> = pieces.into_iter().filter(|(_, piece)| short(piece)).map(|(_, piece)| piece).collect();
        let read_terms = query.terms.iter().filter(|term| !short(&term.text)).count();
        Ok(CheckedSearch { query, snippets, ignored, read_terms })
    }
}

/// Each name is a field of the index (`UnknownField`) and is there one time (`DuplicateField`).
fn check_names<'a>(names: impl Iterator<Item = &'a str>, in_index: impl Fn(&str) -> bool) -> Result<(), SearchError> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !in_index(name) {
            return Err(SearchError::UnknownField { field: name.to_owned() });
        }
        if !seen.insert(name) {
            return Err(SearchError::DuplicateField { field: name.to_owned() });
        }
    }
    Ok(())
}

/// The pragmas of each connection that writes rows: an `INSERT OR REPLACE` that removes a row then runs the delete trigger.
pub const WRITER_PRAGMAS: &str = "PRAGMA recursive_triggers = ON;";

/// The tables of the database that have a search index (the virtual table of `engine().names(table).index` exists), in
/// name order. A table whose name starts with `_` or `sqlite_` is not a collection and is not read.
///
/// # Errors
///
/// A catalog read fails.
pub fn indexed_tables(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut tables = conn
        .prepare("SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    tables.retain(|table| !table.starts_with('_') && !table.starts_with("sqlite_"));
    tables.sort();
    let mut exists = conn.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name = ?1")?;
    let mut indexed = Vec::new();
    for table in tables {
        if exists.exists([engine().names(&table).index])? {
            indexed.push(table);
        }
    }
    Ok(indexed)
}

/// Makes the index of `table` again from the schema's `index` and from the rows: removes every object of the index,
/// also a damaged or a partial one (`IndexNames::reset`), makes the virtual table and the triggers, and fills it. The
/// caller holds the transaction (a savepoint for each table lets the other tables go on when one fails).
///
/// # Errors
///
/// A statement fails, for example when `table` does not exist.
pub fn rebuild_index(conn: &Connection, table: &str, index: &SearchIndex) -> rusqlite::Result<()> {
    let engine = engine();
    let names = engine.names(table);
    // An object of another type with the name of a shadow table (a view, an index, a trigger) stops the drops of
    // `reset`: `DROP TABLE` refuses it. The type is read with a bound name; the keyword is a constant.
    for name in &names.shadow_tables {
        let kind: Option<String> = conn.query_row("SELECT type FROM sqlite_schema WHERE name = ?1", [name], |row| row.get(0)).optional()?;
        let keyword = match kind.as_deref() {
            Some("view") => "VIEW",
            Some("index") => "INDEX",
            Some("trigger") => "TRIGGER",
            _ => continue,
        };
        conn.execute_batch(&format!("DROP {keyword} \"{}\";", name.replace('"', "\"\"")))?;
    }
    for statement in &names.reset {
        conn.execute_batch(statement)?;
    }
    let objects = engine.objects(table, index);
    for statement in &objects.create {
        conn.execute_batch(statement)?;
    }
    conn.execute_batch(&objects.fill)
}

/// False when the index of `table` differs from its rows ([`SearchEngine::is_intact`]). The check reads the whole
/// index and writes nothing.
///
/// # Errors
///
/// The check fails for another reason, for example when `table` has no index.
pub fn index_is_intact(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    engine().is_intact(conn, table)
}

/// Sets the pragmas again after a `with_writer` closure. `Err` says what could not be set.
pub(crate) fn restore_write_pragmas(conn: &Connection) -> Result<(), String> {
    let read = || {
        conn.query_row("PRAGMA recursive_triggers", [], |r| r.get::<_, i64>(0))
            .map_err(|e| format!("PRAGMA recursive_triggers cannot be read: {e}"))
    };
    if read()? == 1 {
        return Ok(());
    }
    tracing::warn!("a closure on the writer thread turned recursive triggers off; they are turned on again");
    conn.execute_batch(WRITER_PRAGMAS).map_err(|e| format!("recursive triggers cannot be turned on: {e}"))?;
    match read()? {
        1 => Ok(()),
        found => Err(format!("recursive triggers do not turn on (PRAGMA recursive_triggers reads {found})")),
    }
}
