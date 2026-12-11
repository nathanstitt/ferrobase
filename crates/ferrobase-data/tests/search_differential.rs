//! The match against a model (spec section 16): the `IN` form over all rows (`Database::search` and
//! `Database::search_window`) and the `EXISTS` form for given ids (`Database::search_window_ids`) give the rows
//! that the model of `support/search_model.rs` keeps, for `words` and for `trigram`.
#[path = "support/search_fixture.rs"]
mod search_fixture;
#[path = "support/search_model.rs"]
mod search_model;
mod support;

use std::{cell::RefCell, collections::BTreeMap};

use ferrobase_data::{
    Analyzer, CollectionName, Database, Direction, MAX_SEARCH_OPS, Nulls, Options, OrderTerm, Row, RowId, Scalar, SearchSpec, User, Value,
    Window, WindowEnd, read_text, test_id,
};
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngAlgorithm, TestCaseError, TestRng, TestRunner},
};
use search_fixture::{integrity, notes_schema, search_db};
use search_model::matches;
use serde_json::json;

const MAX_ROWS: usize = 40;

fn notes() -> CollectionName {
    CollectionName::parse("app/notes").expect("notes")
}

fn reader() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

fn id_asc() -> Vec<OrderTerm> {
    vec![OrderTerm { field: "id".into(), direction: Direction::Asc, nulls: Nulls::Last }]
}

/// One term of the query: a word of the pool, or a phrase of two words.
#[derive(Debug, Clone)]
enum TermSpec {
    Word(usize),
    Phrase(usize, usize),
}

/// One case: the words, the rows (`title`, `body`: word indexes; a `None` body is null), the query, and the subset
/// of the rows for the id form.
#[derive(Debug, Clone)]
struct Case {
    pool: Vec<String>,
    rows: Vec<(Vec<usize>, Option<Vec<usize>>)>,
    terms: Vec<TermSpec>,
    excluded: Vec<usize>,
    prefix: bool,
    cut: usize,
    fields: usize,
    subset: Vec<bool>,
    /// The `limit` of `search`: `None` is 1000; `Some(p)` is 1 + `p` modulo the number of rows.
    limit: Option<usize>,
    /// The end of a second window, at the id of this row (it can be a row that does not match, or no row).
    cursor: Option<usize>,
}

fn case(analyzer: Analyzer) -> impl Strategy<Value = Case> {
    let lengths = if analyzer == Analyzer::Trigram { 3..=5_usize } else { 1..=4_usize };
    let word = lengths
        .prop_flat_map(|length| prop::collection::vec(prop::sample::select(vec!['a', 'b', 'c', 'd', 'e', 'f']), length))
        .prop_map(|letters| letters.into_iter().collect::<String>());
    let pool = prop::collection::vec(word, 6);
    let words = || prop::collection::vec(0..6_usize, 0..=6);
    let row = (words(), prop::option::weighted(0.8, words()));
    let term =
        prop_oneof![3 => (0..6_usize).prop_map(TermSpec::Word), 1 => (0..6_usize, 0..6_usize).prop_map(|(a, b)| TermSpec::Phrase(a, b))];
    (
        pool,
        prop::collection::vec(row, 0..=MAX_ROWS),
        prop::collection::vec(term, 1..=3),
        prop::collection::vec(0..6_usize, 0..=2),
        any::<bool>(),
        0..4_usize,
        0..4_usize,
        prop::collection::vec(any::<bool>(), MAX_ROWS),
        prop::option::weighted(0.75, 0..MAX_ROWS),
        prop::option::weighted(0.5, 0..MAX_ROWS),
    )
        .prop_map(|(pool, rows, terms, excluded, prefix, cut, fields, subset, limit, cursor)| Case {
            pool,
            rows,
            terms,
            excluded,
            prefix,
            cut,
            fields,
            subset,
            limit,
            cursor,
        })
}

impl Case {
    fn text_of(&self, words: &[usize]) -> String {
        words.iter().map(|&w| self.pool[w].as_str()).collect::<Vec<_>>().join(" ")
    }

    /// The text that the user types: the excluded terms first, then the terms, so that the last piece is a term.
    /// With `prefix`, the last term, when it is a word of `words`, loses `cut` letters (at least one stays).
    fn search_text(&self, analyzer: Analyzer) -> String {
        let mut pieces: Vec<String> = self.excluded.iter().map(|&w| format!("-{}", self.pool[w])).collect();
        let last = self.terms.len() - 1;
        for (at, term) in self.terms.iter().enumerate() {
            pieces.push(match term {
                TermSpec::Word(w) if at == last && self.prefix && analyzer != Analyzer::Trigram => {
                    let word = &self.pool[*w];
                    word[..word.len().saturating_sub(self.cut).max(1)].to_owned()
                }
                TermSpec::Word(w) => self.pool[*w].clone(),
                TermSpec::Phrase(a, b) => format!("\"{} {}\"", self.pool[*a], self.pool[*b]),
            });
        }
        pieces.join(" ")
    }

    fn fields(&self) -> Option<Vec<String>> {
        match self.fields {
            1 => Some(vec!["title".into()]),
            2 => Some(vec!["body".into()]),
            3 => Some(vec!["title".into(), "body".into()]),
            _ => None,
        }
    }
}

fn row_id(i: usize) -> String {
    test_id(&format!("r{i:02}"))
}

fn ids(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match &row["id"] {
            Value::Text(id) => id.clone(),
            other => panic!("an id that is not text: {other:?}"),
        })
        .collect()
}

#[derive(Default)]
struct Stats(RefCell<BTreeMap<&'static str, usize>>);

impl Stats {
    fn add(&self, counter: &'static str) {
        *self.0.borrow_mut().entry(counter).or_default() += 1;
    }
}

fn one_case(db: &Database, analyzer: Analyzer, case: &Case, stats: &Stats) -> Result<(), String> {
    // The rows of the case replace those of the last one.
    let stored: Vec<(String, String, Option<String>)> = case
        .rows
        .iter()
        .enumerate()
        .map(|(i, (title, body))| (row_id(i), case.text_of(title), body.as_ref().map(|b| case.text_of(b))))
        .collect();
    let rows = stored.clone();
    db.with_writer(move |conn| -> rusqlite::Result<()> {
        let tx = conn.transaction()?;
        tx.execute(r#"DELETE FROM "app_notes""#, [])?;
        for (id, title, body) in rows {
            tx.execute(r#"INSERT INTO "app_notes" ("id", "title", "body") VALUES (?1, ?2, ?3)"#, rusqlite::params![id, title, body])?;
        }
        tx.commit()
    })
    .map_err(|e| format!("writer: {e}"))?
    .map_err(|e| format!("rows: {e}"))?;
    if !integrity(db, "app_notes") {
        return Err("the index differs from the rows".into());
    }

    let text = case.search_text(analyzer);
    let mut request = json!({ "text": text, "prefix": case.prefix });
    if let Some(fields) = case.fields() {
        request["fields"] = json!(fields);
    }
    let spec: SearchSpec = serde_json::from_value(request).map_err(|e| format!("spec: {e}"))?;
    let collection = &db.schema().collections[&notes()];
    let index = collection.search.clone().ok_or("no index")?;
    let checked = collection.checked_search(&notes(), &spec).map_err(|e| format!("{text:?}: {e}"))?;
    let mut query = read_text(&text, case.prefix).map_err(|e| format!("{text:?}: {e}"))?;
    query.fields = case.fields();

    let model: Vec<String> = stored
        .iter()
        .filter(|(_, title, body)| {
            let fields = BTreeMap::from([("title".to_owned(), Some(title.clone())), ("body".to_owned(), body.clone())]);
            matches(&fields, &index, &query)
        })
        .map(|(id, _, _)| id.clone())
        .collect();

    // The window of `search`: the first `limit` rows of the model in id order; its end is the id of the `limit`-th row,
    // or open when fewer rows match (an id is unique, so the window has no tie).
    let limit = case.limit.map_or(1000, |pick| 1 + pick % stored.len().max(1));
    let snapshot = db.search(&reader(), &notes(), None, &checked, &id_asc(), limit, MAX_SEARCH_OPS).map_err(|e| format!("search: {e}"))?;
    let found = ids(&snapshot.rows);
    let first: Vec<String> = model.iter().take(limit).cloned().collect();
    if found != first {
        return Err(format!("{text:?} ({query:?}), limit {limit}: search gives {found:?}, the model keeps {first:?}"));
    }
    let end = match model.get(limit - 1) {
        Some(id) => WindowEnd::Until(Scalar::Text(id.clone())),
        None => WindowEnd::Open,
    };
    if snapshot.end != end {
        return Err(format!("{text:?}, limit {limit}: the end is {:?}, the model's is {end:?}", snapshot.end));
    }
    let mut ends = vec![snapshot.end];
    if let Some(cursor) = case.cursor {
        ends.push(WindowEnd::Until(Scalar::Text(row_id(cursor))));
    }

    let subset: Vec<String> = stored.iter().zip(&case.subset).filter(|(_, keep)| **keep).map(|((id, _, _), _)| id.clone()).collect();
    let asked: Vec<RowId> = subset.iter().map(|id| RowId::from(id.as_str())).collect();
    let mut expected_ids = Vec::new();
    for end in ends {
        // The model of a window in id order: the matching rows at or before the end.
        let in_model: Vec<String> = model
            .iter()
            .filter(|id| match &end {
                WindowEnd::Open => true,
                WindowEnd::Until(Scalar::Text(last)) => id.as_str() <= last.as_str(),
                WindowEnd::Until(other) => panic!("an end that is not an id: {other:?}"),
            })
            .cloned()
            .collect();
        let window = Window { order: id_asc(), end: end.clone() };
        let in_window =
            db.search_window(&reader(), &notes(), None, &checked, &window, MAX_SEARCH_OPS).map_err(|e| format!("search_window: {e}"))?;
        if ids(&in_window.rows) != in_model {
            return Err(format!("{text:?}, {end:?}: search_window gives {:?}, the model keeps {in_model:?}", ids(&in_window.rows)));
        }
        let by_ids = db
            .search_window_ids(&reader(), &notes(), None, &checked, &window, &asked, MAX_SEARCH_OPS)
            .map_err(|e| format!("search_window_ids: {e}"))?;
        let expected: Vec<String> = in_model.iter().filter(|id| subset.contains(id)).cloned().collect();
        if ids(&by_ids.rows) != expected {
            return Err(format!(
                "{text:?}, {end:?}: search_window_ids of {subset:?} gives {:?}, the model keeps {expected:?}",
                ids(&by_ids.rows)
            ));
        }
        // A closed window was compared when it leaves out a matching row; the id form was tested on it when such a
        // row was asked for.
        let after: Vec<&String> = model.iter().filter(|id| !in_model.contains(id)).collect();
        if !after.is_empty() {
            stats.add("a closed window that leaves out a matching row");
            if after.iter().any(|id| subset.contains(id)) {
                stats.add("an asked id that matches after the end of the window");
            }
        }
        expected_ids.extend(expected);
    }
    let expected = expected_ids;

    if case.terms.iter().any(|t| matches!(t, TermSpec::Phrase(..))) {
        stats.add("a phrase");
    }
    if !query.excluded.is_empty() {
        stats.add("an excluded term");
    }
    if query.terms.iter().any(|t| t.prefix) {
        stats.add("a prefix term");
    }
    if query.fields.is_some() {
        stats.add("fields");
    }
    if stored.iter().any(|(_, _, body)| body.is_none()) {
        stats.add("a null field");
    }
    stats.add(if model.is_empty() { "no match" } else { "a match" });
    if !expected.is_empty() {
        stats.add("an id of the subset that matches");
    }
    Ok(())
}

fn run(runner: &mut TestRunner, analyzer: Analyzer) -> Stats {
    let (_dir, db) = search_db(notes_schema(analyzer), Options::default());
    let stats = Stats::default();
    runner
        .run(&case(analyzer), |case| one_case(&db, analyzer, &case, &stats).map_err(TestCaseError::fail))
        .unwrap_or_else(|e| panic!("{analyzer:?}: {e}"));
    stats
}

fn persisted(cases: u32) -> Config {
    Config {
        cases,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    }
}

#[test]
fn both_forms_equal_the_model() {
    run(&mut TestRunner::new(persisted(500)), Analyzer::Words);
    run(&mut TestRunner::new(persisted(500)), Analyzer::Trigram);
}

#[test]
fn the_strategy_reaches_every_kind_of_query_on_a_fixed_seed() {
    for analyzer in [Analyzer::Words, Analyzer::Trigram] {
        let config = Config { cases: 100, failure_persistence: None, max_shrink_iters: 0, ..Config::default() };
        let stats = run(&mut TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha)), analyzer);
        let counts = stats.0.borrow();
        let mut counters = vec![
            "a phrase",
            "an excluded term",
            "fields",
            "a null field",
            "no match",
            "a match",
            "an id of the subset that matches",
            "a closed window that leaves out a matching row",
            "an asked id that matches after the end of the window",
        ];
        if analyzer == Analyzer::Words {
            counters.push("a prefix term");
        }
        for counter in counters {
            assert!(counts.get(counter).copied().unwrap_or(0) > 0, "{analyzer:?}: no case reaches '{counter}': {counts:?}");
        }
    }
}
