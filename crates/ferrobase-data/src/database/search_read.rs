//! The snapshot of a search (spec sections 8.4 to 8.7): the match is one more condition beside the read rule
//! and the filter, in the `IN` form, and the two statements of an answer run under one budget of operations.
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use rusqlite::Connection;

use super::{
    Condition, Database, ID_CHUNK, OrderedRead, QueryError, Snapshot, chain_text, end_value, projected, read_seq, sql_limit, storage,
};
use crate::{
    authority::Authority,
    expr::Expr,
    names::{CollectionName, RowId},
    order::{Extent, OrderTerm, OrderedSnapshot, Window, WindowEnd, effective_filter},
    rule::ROW_ALIAS,
    scalar::{Row, Scalar, User, Value},
    schema::Collection,
    search::{CheckedSearch, SEARCH_OPS_INTERVAL, Scope, SearchError, SearchSql, engine},
};

/// The marks around a hit in the output of the engine's snippet.
const HIT_START: char = '\u{1}';
const HIT_END: char = '\u{2}';

/// The parts of a search that its statements need: the condition of the match (over all rows or for given ids),
/// and the expression of each snippet with its field.
struct SearchParts {
    matched: SearchSql,
    snippets: Vec<(String, SearchSql)>,
}

impl Database {
    /// The window of a search (spec sections 8.4, 8.5 and 8.7): the rows that `user` may read, that match `filter` and that match `search`,
    /// in the order of `order` then `id`, from the start through the first-term value of the `limit`-th row, ties included. The two
    /// statements together read at most `budget` operations (plus one interval for each statement), else `QueryError::SearchBudget`.
    ///
    /// A search with no term that the analyzer reads gives no row and an open window, and no statement names the index.
    /// Each row is projected for `user`; with snippets it has the key `_snippets` (spec 8.6).
    ///
    /// # Errors
    ///
    /// The errors of `query_ordered` (an unknown collection, the filter, the order, a `limit` outside 1 to 1000 as
    /// `QueryError::InvalidOrder`, more than `RowLimits::snapshot_rows` rows); `QueryError::InvalidSearch` for a collection with no
    /// search index; `QueryError::SearchBudget` when the statements pass `budget`; or a SQLite failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "the inputs of `query_ordered`, the search and its budget; a struct would only rename them"
    )]
    pub fn search(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        search: &CheckedSearch,
        order: &[OrderTerm],
        limit: usize,
        budget: u64,
    ) -> Result<OrderedSnapshot, QueryError> {
        let extent = Extent::Limit(limit);
        // A search is a read of the sync server: the rules of its user apply (part 3a; server code has no search).
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let read = Self::ordered_read(&schema, authority, collection, filter, order, &extent)?;
        let parts = search_parts(read.definition, collection, search, Scope::All)?;
        let Some(parts) = parts else {
            let seq = self.with_reader(read_seq)?;
            tracing::debug!(collection = %collection, seq, "a search with no term gives no row");
            return Ok(OrderedSnapshot { rows: Vec::new(), seq, end: WindowEnd::Open });
        };
        let snapshot = self.with_reader(|conn| {
            let (answer, _) = with_budget(conn, budget, |conn| {
                // The first read of the transaction fixes its snapshot; both statements read the same one.
                let seq = read_seq(conn)?;
                let end = search_end(conn, &read, &parts, limit)?;
                let rows = self.search_rows(conn, authority, collection, &read, &end, &parts)?;
                Ok(OrderedSnapshot { rows, seq, end })
            });
            answer
        });
        match &snapshot {
            Ok(snapshot) => tracing::debug!(
                collection = %collection,
                terms = search.terms(),
                snippets = search.snippets(),
                rows = snapshot.rows.len(),
                open = snapshot.end == WindowEnd::Open,
                seq = snapshot.seq,
                "search"
            ),
            Err(error) => tracing::debug!(collection = %collection, terms = search.terms(), code = error.code(), "a search is refused"),
        }
        snapshot
    }

    /// The rows of the window that ends at `end`, projected for `authority`, with their snippets: at most
    /// `RowLimits::snapshot_rows`, else `QueryError::TooManyRows`.
    fn search_rows(
        &self,
        conn: &Connection,
        authority: &Authority,
        collection: &CollectionName,
        read: &OrderedRead<'_>,
        end: &WindowEnd,
        parts: &SearchParts,
    ) -> Result<Vec<Row>, QueryError> {
        let window = effective_filter(read.filter, read.order.terms(), end);
        let condition = Self::condition(read.schema, read.definition, authority, collection, window.as_ref(), read.order)?;
        let condition = with_condition(&condition, parts.matched.clone());
        limited_search_rows(conn, collection, &condition, authority, &parts.snippets, self.rows.snapshot_rows)
    }

    /// The rows of a live search window, in id order: the full query of the change feed. At most `RowLimits::snapshot_rows`, else `TooManyRows`.
    /// Under `budget` (spec 8.7), as `search`.
    ///
    /// The condition is that of `query_window` (the filter and the window's range, checked as there) AND the match over all rows.
    /// A search with no term that the analyzer reads gives no row and the current `seq`.
    ///
    /// # Errors
    ///
    /// As `query_window`; also `QueryError::InvalidSearch` for a collection with no search index and `QueryError::SearchBudget`.
    pub fn search_window(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        search: &CheckedSearch,
        window: &Window,
        budget: u64,
    ) -> Result<Snapshot, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::checked_condition(&schema, authority, collection, filter, Some(window))?;
        let Some(parts) = search_parts(condition.definition, collection, search, Scope::All)? else {
            return self.no_term_snapshot(collection);
        };
        let condition = with_condition(&condition, parts.matched.clone());
        let snapshot = self.with_reader(|conn| {
            with_budget(conn, budget, |conn| {
                // The first read of the transaction fixes its snapshot; the rows come from the same one.
                let seq = read_seq(conn)?;
                let rows = limited_search_rows(conn, collection, &condition, authority, &parts.snippets, self.rows.snapshot_rows)?;
                Ok(Snapshot { rows, seq })
            })
            .0
        });
        log_answer(collection, search, &snapshot, "search window");
        snapshot
    }

    /// The rows among `ids` that `search_window` with the same arguments gives: the id query of the change feed. No row limit.
    /// All chunks of ids together run under `budget`.
    ///
    /// The ids are sorted and made distinct, and bound in chunks of `ID_CHUNK`, all in one read transaction. Each row asks
    /// the index (`Scope::Ids`).
    ///
    /// # Errors
    ///
    /// As `search_window`, except that there is no row limit.
    #[expect(
        clippy::too_many_arguments,
        reason = "the inputs of `query_window_ids`, the search and its budget; a struct would only rename them"
    )]
    pub fn search_window_ids(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        search: &CheckedSearch,
        window: &Window,
        ids: &[RowId],
        budget: u64,
    ) -> Result<Snapshot, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::checked_condition(&schema, authority, collection, filter, Some(window))?;
        let Some(parts) = search_parts(condition.definition, collection, search, Scope::Ids)? else {
            return self.no_term_snapshot(collection);
        };
        let condition = with_condition(&condition, parts.matched.clone());
        // Sorted by bytes, as the rows are: the chunks' rows then follow each other in id order.
        let unique: Vec<&RowId> = ids.iter().collect::<BTreeSet<_>>().into_iter().collect();
        let snapshot = self.with_reader(|conn| {
            with_budget(conn, budget, |conn| {
                // The first read of the transaction fixes its snapshot; every chunk reads the same one.
                let seq = read_seq(conn)?;
                let mut rows = Vec::new();
                for chunk in unique.chunks(ID_CHUNK) {
                    let marks = vec!["?"; chunk.len()].join(", ");
                    let mut asked =
                        Condition { sql: format!("({}) AND {ROW_ALIAS}.\"id\" IN ({marks})", condition.sql), ..condition.clone() };
                    asked.params.extend(chunk.iter().map(|id| Scalar::Text(id.to_string())));
                    let (found, snippets) = select_search_rows(conn, collection, &asked, &parts.snippets, None)?;
                    rows.extend(with_snippets(projected(condition.definition, authority, found), snippets, !parts.snippets.is_empty()));
                }
                Ok(Snapshot { rows, seq })
            })
            .0
        });
        log_answer(collection, search, &snapshot, "search id query");
        snapshot
    }

    /// The answer of a search with no term that the analyzer reads: no row, and the current `seq`.
    fn no_term_snapshot(&self, collection: &CollectionName) -> Result<Snapshot, QueryError> {
        let seq = self.with_reader(read_seq)?;
        tracing::debug!(collection = %collection, seq, "a search with no term gives no row");
        Ok(Snapshot { rows: Vec::new(), seq })
    }
}

/// Logs an answer of a live search: the collection and counts, or the error code; never the text.
fn log_answer(collection: &CollectionName, search: &CheckedSearch, answer: &Result<Snapshot, QueryError>, what: &'static str) {
    match answer {
        Ok(snapshot) => {
            tracing::debug!(collection = %collection, terms = search.terms(), rows = snapshot.rows.len(), seq = snapshot.seq, "{what}");
        }
        Err(error) => tracing::debug!(collection = %collection, terms = search.terms(), code = error.code(), "{what} is refused"),
    }
}

/// The rows of `condition` with their snippets, projected for `authority`, in its order: at most `limit`
/// (`RowLimits::snapshot_rows`), else `QueryError::TooManyRows`.
fn limited_search_rows(
    conn: &Connection,
    collection: &CollectionName,
    condition: &Condition<'_>,
    authority: &Authority,
    snippets: &[(String, SearchSql)],
    limit: usize,
) -> Result<Vec<Row>, QueryError> {
    let (rows, parts) = select_search_rows(conn, collection, condition, snippets, Some(limit.saturating_add(1)))?;
    if rows.len() > limit {
        return Err(QueryError::TooManyRows { limit });
    }
    Ok(with_snippets(projected(condition.definition, authority, rows), parts, !snippets.is_empty()))
}

/// The rows with the key `_snippets`, when the search asks for snippets (spec 8.6).
fn with_snippets(mut rows: Vec<Row>, snippets: Vec<RowSnippets>, asked: bool) -> Vec<Row> {
    if asked {
        for (row, snippets) in rows.iter_mut().zip(snippets) {
            row.insert("_snippets".into(), Value::Json(serde_json::Value::Object(snippets)));
        }
    }
    rows
}

/// The match (in the form of `scope`) and the snippets of `search` for `definition`, or `None` for a search with no
/// term that the analyzer reads.
fn search_parts(
    definition: &Collection,
    collection: &CollectionName,
    search: &CheckedSearch,
    scope: Scope,
) -> Result<Option<SearchParts>, QueryError> {
    let index =
        definition.search.as_ref().ok_or_else(|| QueryError::InvalidSearch(SearchError::NoIndex { collection: collection.to_string() }))?;
    if !search.has_term() {
        return Ok(None);
    }
    let table = collection.table();
    let engine = engine();
    let matched = engine.condition(&table, index, search.query(), scope);
    let snippets = search
        .snippet_fields()
        .iter()
        .map(|(field, tokens)| (field.clone(), engine.snippet(&table, index, search.query(), field, *tokens)))
        .collect();
    Ok(Some(SearchParts { matched, snippets }))
}

/// The end value of the window: `end_value` over the read rule, the filter and the match.
fn search_end(conn: &Connection, read: &OrderedRead<'_>, parts: &SearchParts, limit: usize) -> Result<WindowEnd, QueryError> {
    end_value(conn, &with_condition(&read.base, parts.matched.clone()), read.order, limit)
}

/// `condition` AND `extra`: the text is `({condition.sql}) AND {extra.text}`, and the values of `extra` come after `condition.params`.
fn with_condition<'a>(condition: &Condition<'a>, extra: SearchSql) -> Condition<'a> {
    let mut params = condition.params.clone();
    params.extend(extra.params);
    Condition { sql: format!("({}) AND {}", condition.sql, extra.text), params, ..condition.clone() }
}

/// The name of the column of the snippet of `field`. A field name is a validated schema name.
fn snippet_column(field: &str) -> String {
    format!("\"__s_{field}\"")
}

/// `SELECT r."<field>", ..., r."_version"[, <snippet> AS "__s_<field>" ...] FROM {source} WHERE {sql} ORDER BY {order_by}[ LIMIT ?]`
/// The values: those of the snippets (they are in the select list, before the source), then `condition.params`, then the limit.
fn search_select(
    condition: &Condition<'_>,
    snippets: &[(String, SearchSql)],
    limit: Option<usize>,
) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { definition, source, sql, params: condition_params, order_by, .. } = condition;
    let mut columns: Vec<String> = definition.fields.keys().map(|f| format!("{ROW_ALIAS}.\"{f}\"")).collect();
    columns.push(format!("{ROW_ALIAS}.\"_version\""));
    let mut params = Vec::new();
    for (field, snippet) in snippets {
        columns.push(format!("{} AS {}", snippet.text, snippet_column(field)));
        params.extend(snippet.params.iter().cloned());
    }
    params.extend(condition_params.iter().cloned());
    let limit = match limit {
        Some(limit) => {
            params.push(sql_limit(limit));
            " LIMIT ?"
        }
        None => "",
    };
    Ok((format!("SELECT {} FROM {source} WHERE {sql} ORDER BY {order_by}{limit}", columns.join(", ")), params))
}

/// The snippets of one row: each asked field whose snippet is not NULL, with its parts.
type RowSnippets = serde_json::Map<String, serde_json::Value>;

/// The rows of `condition` with their snippets, in its order, at most `limit` of them when there is a limit.
fn select_search_rows(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    snippets: &[(String, SearchSql)],
    limit: Option<usize>,
) -> Result<(Vec<Row>, Vec<RowSnippets>), QueryError> {
    let collection = condition.definition;
    let (text, params) = search_select(condition, snippets, limit)?;
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut raw_rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
    let (mut rows, mut row_snippets) = (Vec::new(), Vec::new());
    while let Some(raw) = raw_rows.next().map_err(storage)? {
        let mut row = Row::new();
        for (index, (field, spec)) in collection.fields.iter().enumerate() {
            let value = Value::from_stored(&spec.field_type, raw.get_ref(index).map_err(storage)?)
                .map_err(|e| QueryError::Storage(format!("collection \"{name}\", field \"{field}\": {}", chain_text(&e))))?;
            row.insert(field.clone(), value);
        }
        let version: i64 = raw.get(collection.fields.len()).map_err(storage)?;
        row.insert("_version".into(), Value::Int(version));
        let mut parts = RowSnippets::new();
        for (offset, (field, _)) in snippets.iter().enumerate() {
            let snippet: Option<String> = raw.get(collection.fields.len() + 1 + offset).map_err(storage)?;
            if let Some(snippet) = snippet {
                let list = split_marks(&snippet).into_iter().map(serde_json::Value::String).collect();
                parts.insert(field.clone(), serde_json::Value::Array(list));
            }
        }
        rows.push(row);
        row_snippets.push(parts);
    }
    Ok((rows, row_snippets))
}

/// The parts of the output of the engine's snippet: plain text at the places 0, 2, 4 and hits at 1, 3, 5. It splits at U+0001 and U+0002.
fn split_marks(text: &str) -> Vec<String> {
    text.split([HIT_START, HIT_END]).map(str::to_owned).collect()
}

/// Removes the progress handler of its connection when it drops, also on an error or a panic.
struct HandlerGuard<'c>(&'c Connection);

impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) {
        self.0.progress_handler(0, None::<fn() -> bool>);
    }
}

/// Runs `read` with SQLite's progress handler on `conn`: one counter for all statements of `read`, an interval of
/// `SEARCH_OPS_INTERVAL`; the handler stops a statement when the counter passes `budget`. A guard removes the handler
/// when it drops, also on an error or a panic. Gives the result and the operations counted. When the handler stopped a
/// statement, the result is `QueryError::SearchBudget`, whatever error the statement's caller made of the stop.
fn with_budget<T>(conn: &Connection, budget: u64, read: impl FnOnce(&Connection) -> Result<T, QueryError>) -> (Result<T, QueryError>, u64) {
    let counted = Arc::new(AtomicU64::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    let interval = i32::try_from(SEARCH_OPS_INTERVAL).unwrap_or(i32::MAX);
    let (counter, flag) = (counted.clone(), stopped.clone());
    conn.progress_handler(
        interval,
        Some(move || {
            let now = counter.fetch_add(SEARCH_OPS_INTERVAL, Ordering::SeqCst).saturating_add(SEARCH_OPS_INTERVAL);
            let stop = now > budget;
            if stop {
                flag.store(true, Ordering::SeqCst);
            }
            stop
        }),
    );
    let guard = HandlerGuard(conn);
    let result = read(conn);
    drop(guard);
    let ops = counted.load(Ordering::SeqCst);
    match result {
        Err(_) if stopped.load(Ordering::SeqCst) => (Err(QueryError::SearchBudget { budget, ops }), ops),
        result => (result, ops),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        names::{PackageName, test_id},
        order::{Direction, Nulls},
        schema::Schema,
        search::{SearchSpec, read_text},
    };

    #[test]
    fn split_snippet_gives_plain_and_hit_parts() {
        assert_eq!(split_marks(""), [""]);
        assert_eq!(split_marks("no mark here"), ["no mark here"]);
        assert_eq!(split_marks("\u{1}hit\u{2} and more"), ["", "hit", " and more"]);
        assert_eq!(split_marks("a \u{1}b\u{2} c \u{1}d\u{2}"), ["a ", "b", " c ", "d", ""]);
    }

    const ALLOW: &str = r#""rules": { "read": {}, "create": {}, "update": {}, "delete": {} }"#;

    /// A database with `demo/notes` (title, body) and a search index on both, with 4000 notes of `many` and 20 of `few`.
    fn budget_db() -> (tempfile::TempDir, Database) {
        let core = format!(r#"{{"formatVersion": 6, "collections": {{ "users": {{ "fields": {{}}, "indexes": [], {ALLOW} }} }} }}"#);
        let app = format!(
            r#"{{"formatVersion": 6, "collections": {{ "notes": {{
                "fields": {{ "title": {{ "type": "text", "required": true }}, "body": {{ "type": "text", "required": false }} }},
                "indexes": [], {ALLOW},
                "search": {{ "fields": ["title", "body"], "analyzer": "words", "prefixIndex": true }}
            }} }} }}"#
        );
        let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).expect("core");
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").expect("package"), &app).expect("app")).expect("merge");
        schema.validate().expect("valid");
        let index = schema.collections[&notes()].search.clone().expect("index");
        let mut ddl = String::from(
            r#"CREATE TABLE "users" ("id" TEXT PRIMARY KEY, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
            CREATE TABLE "demo_notes" ("id" TEXT NOT NULL UNIQUE, "title" TEXT NOT NULL, "body" TEXT, "_version" INTEGER NOT NULL DEFAULT 1,
                "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;
            CREATE INDEX "ix_demo_notes:_seq" ON "demo_notes" ("_seq");
            "#,
        );
        for statement in engine().objects("demo_notes", &index).create {
            ddl.push_str(&statement);
            ddl.push('\n');
        }
        let dir = ferrobase_testlog::private_tempdir();
        let db = Database::open(&dir.path().join("data"), schema, super::super::Options::default()).expect("open");
        db.with_writer(move |conn| -> rusqlite::Result<()> {
            conn.execute_batch(&ddl)?;
            let tx = conn.transaction()?;
            {
                let mut insert = tx.prepare(r#"INSERT INTO "demo_notes" ("id", "title", "body") VALUES (?1, ?2, 'text')"#)?;
                for i in 0..4020 {
                    insert.execute(rusqlite::params![test_id(&format!("m{i:05}")), if i < 4000 { "many words" } else { "few words" }])?;
                }
            }
            tx.commit()
        })
        .expect("writer")
        .expect("rows");
        (dir, db)
    }

    fn notes() -> CollectionName {
        CollectionName::parse("demo/notes").expect("notes")
    }

    fn alice() -> User {
        crate::scalar::test_user(test_id("alice"), "member")
    }

    fn id_desc() -> Vec<OrderTerm> {
        vec![OrderTerm { field: "id".into(), direction: Direction::Desc, nulls: Nulls::Last }]
    }

    fn checked(db: &Database, text: &str) -> CheckedSearch {
        let spec: SearchSpec = serde_json::from_value(serde_json::json!({ "text": text })).expect("spec");
        db.schema().collections[&notes()].checked_search(&notes(), &spec).expect("checked")
    }

    /// The budget counts the end-value statement and the rows statement together: a budget that each passes alone
    /// stops the pair.
    #[test]
    fn the_budget_counts_the_statement_pair() {
        let (_dir, db) = budget_db();
        let (user, order, extent) = (alice(), id_desc(), Extent::Limit(50));
        let authority = Authority::User(user.clone());
        let schema = db.schema();
        let read = Database::ordered_read(&schema, &authority, &notes(), None, &order, &extent).expect("read");
        let parts = search_parts(read.definition, &notes(), &checked(&db, "many"), Scope::All).expect("parts").expect("a term");
        let (end_ops, rows_ops) = db
            .with_reader(|conn| {
                let (end, end_ops) = with_budget(conn, u64::MAX, |conn| search_end(conn, &read, &parts, 50));
                let end = end?;
                let (rows, rows_ops) = with_budget(conn, u64::MAX, |conn| db.search_rows(conn, &authority, &notes(), &read, &end, &parts));
                assert_eq!(rows?.len(), 50);
                Ok((end_ops, rows_ops))
            })
            .expect("unbounded reads");
        let interval = SEARCH_OPS_INTERVAL;
        assert!(end_ops >= 20 * interval && rows_ops >= 20 * interval, "end {end_ops}, rows {rows_ops}");
        let budget = end_ops.max(rows_ops) + end_ops.min(rows_ops) / 2;
        db.with_reader(|conn| {
            let (end, _) = with_budget(conn, budget, |conn| search_end(conn, &read, &parts, 50));
            let end = end.expect("the end value alone passes");
            let (rows, _) = with_budget(conn, budget, |conn| db.search_rows(conn, &authority, &notes(), &read, &end, &parts));
            rows.expect("the rows alone pass");
            Ok(())
        })
        .expect("reads");
        let pair = db.search(&user, &notes(), None, &checked(&db, "many"), &order, 50, budget);
        assert!(matches!(pair, Err(QueryError::SearchBudget { .. })), "budget {budget}: {pair:?}");
    }

    /// The `Scope::Ids` statement for 3 ids reads far less than the budget at which the search of the same word stops.
    #[test]
    fn the_id_query_is_not_affected() {
        let (_dir, db) = budget_db();
        let (user, order, extent) = (alice(), id_desc(), Extent::Limit(50));
        let schema = db.schema();
        let read = Database::ordered_read(&schema, &Authority::User(user.clone()), &notes(), None, &order, &extent).expect("read");
        let index = read.definition.search.clone().expect("index");
        let query = read_text("many", false).expect("text");
        let by_ids = engine().condition("demo_notes", &index, &query, Scope::Ids);
        let ids: Vec<crate::names::RowId> = ["m00001", "m00002", "m00003"].iter().map(|n| crate::names::RowId::from(test_id(n))).collect();
        let id_refs: Vec<&crate::names::RowId> = ids.iter().collect();
        let condition = with_condition(&read.base, by_ids);
        let (text, params) = super::super::ids_statement(&condition, &id_refs).expect("statement");
        let rows = db
            .with_reader(|conn| {
                let (rows, _) = with_budget(conn, 20_000, |conn| {
                    let mut rows = Vec::new();
                    super::super::each_row(conn, &notes(), read.definition, &text, &params, |row| {
                        rows.push(row);
                        Ok(())
                    })?;
                    Ok(rows)
                });
                rows
            })
            .expect("the id query passes");
        assert_eq!(rows.len(), 3);
        let search = db.search(&user, &notes(), None, &checked(&db, "many"), &order, 50, 20_000);
        assert!(matches!(search, Err(QueryError::SearchBudget { .. })), "{search:?}");
    }

    #[test]
    fn the_handler_is_removed_after_a_read() {
        let (_dir, db) = budget_db();
        let count = db
            .with_reader(|conn| {
                let (small, _) = with_budget(conn, 1, |conn| conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).map_err(storage));
                assert_eq!(small?, 1);
                conn.query_row(
                    "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 1000000) SELECT count(*) FROM c",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(storage)
            })
            .expect("the long statement runs to its end");
        assert_eq!(count, 1_000_000);
    }

    /// A stop inside the guard also removes the handler.
    #[test]
    fn a_stopped_read_gives_the_budget_error_and_removes_the_handler() {
        let (_dir, db) = budget_db();
        db.with_reader(|conn| {
            let long = "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 1000000) SELECT count(*) FROM c";
            let (stopped, ops) = with_budget(conn, 5_000, |conn| conn.query_row(long, [], |r| r.get::<_, i64>(0)).map_err(storage));
            assert_eq!(stopped, Err(QueryError::SearchBudget { budget: 5_000, ops: 6_000 }));
            assert_eq!(ops, 6_000);
            assert_eq!(conn.query_row(long, [], |r| r.get::<_, i64>(0)).map_err(storage)?, 1_000_000);
            Ok(())
        })
        .expect("reads");
    }
}
