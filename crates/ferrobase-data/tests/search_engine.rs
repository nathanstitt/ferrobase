//! The engine interface and the FTS5 engine (spec sections 6.2, 6.3, 8.3, 8.4 and 12).
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrobase_data::Scalar;
use ferrobase_data::search::{
    Analyzer, IndexNames, MAX_SEARCH_TEXT_BYTES, Scope, SearchIndex, SearchQuery, SearchSql, Term, engine, read_text,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, FileFailurePersistence, TestRunner};
use rusqlite::{Connection, params_from_iter};

const TABLE: &str = "notes_notes";

fn index(analyzer: Analyzer, prefix_index: bool) -> SearchIndex {
    SearchIndex { fields: vec!["title".to_owned(), "body".to_owned()], analyzer, prefix_index }
}

// ---- The objects ----

const VT_WORDS_PREFIX: &str = r#"CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);"#;
const VT_WORDS: &str = r#"CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2'
);"#;
const VT_ENGLISH: &str = r#"CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='porter unicode61 remove_diacritics 2', prefix='2 3'
);"#;
const VT_TRIGRAM: &str = r#"CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='trigram remove_diacritics 1'
);"#;
const AI: &str = r#"CREATE TRIGGER "_notes_notes:fts_ai" AFTER INSERT ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;"#;
const AD: &str = r#"CREATE TRIGGER "_notes_notes:fts_ad" AFTER DELETE ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
END;"#;
const AU: &str = r#"CREATE TRIGGER "_notes_notes:fts_au" AFTER UPDATE OF "title", "body", "_doc" ON "notes_notes"
WHEN old."title" IS NOT new."title" OR old."body" IS NOT new."body" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
    INSERT INTO "_notes_notes:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;"#;
const FILL: &str = r#"INSERT INTO "_notes_notes:fts"("_notes_notes:fts") VALUES ('rebuild');"#;
const CHECK: &str = r#"INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rank) VALUES ('integrity-check', 1);"#;
const DROP: [&str; 4] = [
    r#"DROP TRIGGER "_notes_notes:fts_ai";"#,
    r#"DROP TRIGGER "_notes_notes:fts_ad";"#,
    r#"DROP TRIGGER "_notes_notes:fts_au";"#,
    r#"DROP TABLE "_notes_notes:fts";"#,
];

/// The tables in which FTS5 keeps an index with external content.
const SHADOW_TABLES: [&str; 4] = ["_notes_notes:fts_data", "_notes_notes:fts_idx", "_notes_notes:fts_docsize", "_notes_notes:fts_config"];

/// `data reindex` removes a damaged index with these. FTS5 cannot open (and so cannot drop) its table without a
/// config table that holds a valid version, so that table is made again first, also when it is there with a wrong
/// version or a wrong shape.
const RESET: [&str; 11] = [
    r#"DROP TABLE IF EXISTS "_notes_notes:fts_config";"#,
    r#"CREATE TABLE "_notes_notes:fts_config"(k PRIMARY KEY, v) WITHOUT ROWID;"#,
    r#"INSERT INTO "_notes_notes:fts_config"(k, v) VALUES ('version', 4);"#,
    r#"DROP TRIGGER IF EXISTS "_notes_notes:fts_ai";"#,
    r#"DROP TRIGGER IF EXISTS "_notes_notes:fts_ad";"#,
    r#"DROP TRIGGER IF EXISTS "_notes_notes:fts_au";"#,
    r#"DROP TABLE IF EXISTS "_notes_notes:fts";"#,
    r#"DROP TABLE IF EXISTS "_notes_notes:fts_data";"#,
    r#"DROP TABLE IF EXISTS "_notes_notes:fts_idx";"#,
    r#"DROP TABLE IF EXISTS "_notes_notes:fts_docsize";"#,
    r#"DROP TABLE IF EXISTS "_notes_notes:fts_config";"#,
];

#[test]
fn the_objects_are_the_text_of_the_spec() {
    let names = engine().names(TABLE);
    assert_eq!(
        names,
        IndexNames {
            index: "_notes_notes:fts".to_owned(),
            triggers: ["_notes_notes:fts_ai".to_owned(), "_notes_notes:fts_ad".to_owned(), "_notes_notes:fts_au".to_owned()],
            fill: FILL.to_owned(),
            check: CHECK.to_owned(),
            drop: DROP.map(str::to_owned).to_vec(),
            shadow_tables: SHADOW_TABLES.map(str::to_owned).to_vec(),
            reset: RESET.map(str::to_owned).to_vec(),
        }
    );
    let cases = [
        (index(Analyzer::Words, true), VT_WORDS_PREFIX),
        (index(Analyzer::Words, false), VT_WORDS),
        (index(Analyzer::English, true), VT_ENGLISH),
        (index(Analyzer::Trigram, false), VT_TRIGRAM),
    ];
    for (index, virtual_table) in cases {
        let objects = engine().objects(TABLE, &index);
        assert_eq!(objects.create, [virtual_table, AI, AD, AU], "{:?}", index.analyzer);
        assert_eq!(objects.fill, FILL);
        assert_eq!(objects.drop, DROP);
    }
}

#[test]
fn objects_and_names_agree() {
    for table in ["notes_notes", "a", "core_users"] {
        for analyzer in [Analyzer::Words, Analyzer::English, Analyzer::Trigram] {
            let objects = engine().objects(table, &index(analyzer, analyzer != Analyzer::Trigram));
            let names = engine().names(table);
            assert_eq!(objects.fill, names.fill, "{table}");
            assert_eq!(objects.drop, names.drop, "{table}");
            assert_eq!(names.index, format!("_{table}:fts"));
        }
    }
}

// ---- The MATCH text ----

fn query(text: &str, prefix: bool, fields: Option<&[&str]>) -> SearchQuery {
    let mut query = read_text(text, prefix).unwrap();
    query.fields = fields.map(|f| f.iter().map(|s| (*s).to_owned()).collect());
    query
}

fn match_text(index: &SearchIndex, query: &SearchQuery) -> String {
    let sql = engine().condition(TABLE, index, query, Scope::All);
    assert_eq!(sql.params.len(), 1);
    match &sql.params[0] {
        Scalar::Text(text) => text.clone(),
        other => panic!("the bound value is not text: {other:?}"),
    }
}

#[test]
fn the_match_text_of_each_row_of_the_spec_table() {
    let words = index(Analyzer::Words, true);
    let rows: [(&str, bool, Option<&[&str]>, &str); 5] = [
        ("quick fo", true, None, r#"("quick" "fo"*)"#),
        (r#""brown fox" -trot -"no way""#, false, None, r#"(("brown fox") NOT ("trot" OR "no way"))"#),
        (r#"say "hi"#, false, None, r#"("say" "hi")"#),
        ("fox AND (NEAR *", false, None, r#"("fox" "AND" "(NEAR" "*")"#),
        ("fo", true, Some(&["title"]), r#"{"title"} : ("fo"*)"#),
    ];
    for (text, prefix, fields, expected) in rows {
        assert_eq!(match_text(&words, &query(text, prefix, fields)), expected, "{text:?}");
    }
    let quoted = SearchQuery { terms: vec![Term { text: "say \"hi\"".to_owned(), prefix: false }], excluded: vec![], fields: None };
    assert_eq!(match_text(&words, &quoted), r#"("say ""hi""")"#);
    assert_eq!(match_text(&index(Analyzer::Trigram, false), &query("quick fo", true, None)), r#"("quick" "fo")"#);
    let excluded_prefix = query("fo -bar", true, None);
    assert_eq!(match_text(&words, &excluded_prefix), r#"(("fo") NOT ("bar"))"#);
}

/// FTS5 puts the `*` of a piece on its last token: `"!a"*` is `a*`, which reads every word that starts with
/// `a`. So the minimum prefix length counts the letters and digits of the last token, not the piece.
#[test]
fn a_prefix_needs_a_last_token_of_two_letters_or_digits() {
    let words = index(Analyzer::Words, true);
    let english = index(Analyzer::English, true);
    let trigram = index(Analyzer::Trigram, false);
    let rows = [
        ("!a", r#"("!a")"#),
        ("a.b", r#"("a.b")"#),
        ("ab.c", r#"("ab.c")"#),
        ("a.bc", r#"("a.bc"*)"#),
        ("fo!", r#"("fo!"*)"#),
        ("!!", r#"("!!")"#),
    ];
    for (text, expected) in rows {
        assert_eq!(match_text(&words, &query(text, true, None)), expected, "{text:?}");
        assert_eq!(match_text(&english, &query(text, true, None)), expected, "{text:?}");
    }
    // A trigram piece is a substring already: no `*`, whatever its last token.
    for text in ["!a", "a.bc", "abc"] {
        assert_eq!(match_text(&trigram, &query(text, true, None)), format!("(\"{text}\")"), "{text:?}");
    }
}

#[test]
fn the_condition_and_the_snippet_are_the_text_of_the_spec() {
    let words = index(Analyzer::Words, true);
    let q = query("quick fo", true, None);
    let all = engine().condition(TABLE, &words, &q, Scope::All);
    assert_eq!(all.text, r#"r."_doc" IN (SELECT rowid FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ?)"#);
    let ids = engine().condition(TABLE, &words, &q, Scope::Ids);
    assert_eq!(ids.text, r#"EXISTS (SELECT 1 FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ? AND rowid = r."_doc")"#);
    assert_eq!(ids.params, all.params);
    let snippet = engine().snippet(TABLE, &words, &q, "body", 16);
    assert_eq!(
        snippet,
        SearchSql {
            text: r#"(SELECT snippet("_notes_notes:fts", 1, char(1), char(2), '…', ?) FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ? AND rowid = r."_doc")"#.to_owned(),
            params: vec![Scalar::Int(16), Scalar::Text(r#"("quick" "fo"*)"#.to_owned())],
        }
    );
    assert!(engine().snippet(TABLE, &words, &q, "title", 1).text.contains("snippet(\"_notes_notes:fts\", 0,"));
}

// ---- The objects in SQLite ----

/// An in-memory database with the table `notes_notes` in the layout with `_doc`, and its index.
fn database(index: &SearchIndex) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch(
        r#"PRAGMA recursive_triggers = ON;
        CREATE TABLE "notes_notes" ("id" TEXT NOT NULL UNIQUE, "body" TEXT, "title" TEXT,
            "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;"#,
    )
    .unwrap();
    for statement in engine().objects(TABLE, index).create {
        conn.execute_batch(&statement).unwrap();
    }
    conn
}

fn check(conn: &Connection) {
    conn.execute_batch(&engine().names(TABLE).check).unwrap();
}

// Allowed text built from a variable in this file: each statement embeds the condition or the snippet that the search
// engine under test generates, and runs it as the product does.
fn ids(conn: &Connection, sql: &SearchSql) -> Vec<String> {
    let text = format!(r#"SELECT r."id" FROM "notes_notes" AS r WHERE {} ORDER BY r."id""#, sql.text);
    let mut statement = conn.prepare(&text).unwrap();
    statement.query_map(params_from_iter(&sql.params), |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

#[test]
fn the_objects_run_and_the_index_follows_a_row() {
    let words = index(Analyzer::Words, true);
    let conn = database(&words);
    let fox = engine().condition(TABLE, &words, &query("fox", false, None), Scope::All);
    let cat = engine().condition(TABLE, &words, &query("cat", false, None), Scope::All);
    conn.execute(r#"INSERT INTO "notes_notes"("id", "title", "body") VALUES ('a', 'the fox', 'runs')"#, []).unwrap();
    check(&conn);
    assert_eq!(ids(&conn, &fox), ["a"]);
    conn.execute(r#"UPDATE "notes_notes" SET "title" = 'the cat' WHERE "id" = 'a'"#, []).unwrap();
    check(&conn);
    assert_eq!(ids(&conn, &fox), Vec::<String>::new());
    assert_eq!(ids(&conn, &cat), ["a"]);
    conn.execute(r#"DELETE FROM "notes_notes" WHERE "id" = 'a'"#, []).unwrap();
    check(&conn);
    assert_eq!(ids(&conn, &cat), Vec::<String>::new());
    conn.execute_batch(&engine().names(TABLE).fill).unwrap();
    for statement in engine().names(TABLE).drop {
        conn.execute_batch(&statement).unwrap();
    }
    let left: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema WHERE name LIKE '\\_notes%' ESCAPE '\\'", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "the drop statements leave no object of the index");
}

#[test]
fn a_snippet_of_a_field_outside_the_index_is_refused_by_sqlite() {
    let words = index(Analyzer::Words, true);
    let conn = database(&words);
    conn.execute(r#"INSERT INTO "notes_notes"("id", "title", "body") VALUES ('a', 'the fox', 'runs')"#, []).unwrap();
    let snippet = engine().snippet(TABLE, &words, &query("fox", false, None), "id", 8);
    let text = format!(r#"SELECT {} FROM "notes_notes" AS r"#, snippet.text);
    let result = conn.query_row(&text, params_from_iter(&snippet.params), |r| r.get::<_, Option<String>>(0));
    assert!(result.is_err(), "{result:?}");
}

#[test]
fn the_engine_index_does_nothing() {
    let words = index(Analyzer::Words, true);
    let conn = database(&words);
    conn.execute(r#"INSERT INTO "notes_notes"("id", "title", "body") VALUES ('a', 'the fox', 'runs')"#, []).unwrap();
    let version = |conn: &Connection| conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)).unwrap();
    let (before, changes) = (version(&conn), conn.total_changes());
    assert_eq!(engine().index(&conn, &[]), Ok(()));
    assert_eq!((version(&conn), conn.total_changes()), (before, changes));
}

// ---- Both forms ----

const WORDS: [&str; 8] = ["fox", "dog", "cat", "owl", "bee", "elk", "yak", "emu"];

#[test]
fn both_forms_give_the_same_rows() {
    let words = index(Analyzer::Words, true);
    let conn = database(&words);
    for n in 0..50_usize {
        let title = format!("{} {}", WORDS[n % 8], WORDS[(n / 8) % 8]);
        let body = format!("{} {} {}", WORDS[(n * 3) % 8], WORDS[(n * 5 + 1) % 8], WORDS[(n / 7) % 8]);
        conn.execute(r#"INSERT INTO "notes_notes"("id", "title", "body") VALUES (?, ?, ?)"#, (format!("{n:02}"), title, body)).unwrap();
    }
    let queries = [
        ("fox", false, None),
        ("fox dog", false, None),
        ("\"fox dog\"", false, None),
        ("fox -dog", false, None),
        ("ca", true, None),
        ("e", true, None),
        ("el", true, None),
        ("owl bee", false, None),
        ("owl -bee -cat", false, None),
        ("yak", false, Some(&["title"][..])),
        ("yak", false, Some(&["body"][..])),
        ("yak emu", false, Some(&["title", "body"][..])),
        ("gnu", false, None),
        ("!!!", false, None),
        ("fox !!!", false, None),
        ("fox -!!!", false, None),
        ("\"  \"", false, None),
        ("AND", false, None),
        ("cat \"dog fox\"", false, None),
        ("e", true, Some(&["title"][..])),
    ];
    let (mut some, mut none) = (0, 0);
    let mut select = conn.prepare(r#"SELECT r."id" FROM "notes_notes" AS r ORDER BY r."id""#).unwrap();
    let all_ids: Vec<String> = select.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    for (text, prefix, fields) in queries {
        let q = query(text, prefix, fields);
        let by_index = ids(&conn, &engine().condition(TABLE, &words, &q, Scope::All));
        let by_id = engine().condition(TABLE, &words, &q, Scope::Ids);
        let mut asked = conn.prepare(&format!(r#"SELECT {} FROM "notes_notes" AS r WHERE r."id" = ?"#, by_id.text)).unwrap();
        let mut matched = Vec::new();
        for id in &all_ids {
            let values = by_id.params.iter().cloned().chain([Scalar::Text(id.clone())]);
            let hit: i64 = asked.query_row(params_from_iter(values), |r| r.get(0)).unwrap();
            assert!(hit == 0 || hit == 1, "{text:?}: {hit}");
            if hit == 1 {
                matched.push(id.clone());
            }
        }
        assert_eq!(by_index, matched, "{text:?}");
        if matched.is_empty() {
            none += 1;
        } else {
            some += 1;
        }
        assert!(matched.len() < all_ids.len(), "{text:?} matches every row");
    }
    assert!(some > 10 && none > 2, "queries with rows {some}, with no row {none}");
}

// ---- Any query ----

/// The fields, the terms (text, `*`) and the excluded terms of a MATCH text.
type Parsed = (Option<Vec<String>>, Vec<(String, bool)>, Vec<String>);

/// Reads a MATCH text back with the grammar of spec section 8.3: the fields, the terms (text, `*`) and the
/// excluded terms. `None` when a character outside an FTS5 string is not one of the grammar.
fn parse_match(text: &str) -> Option<Parsed> {
    fn string(rest: &mut &str) -> Option<String> {
        *rest = rest.strip_prefix('"')?;
        let mut out = String::new();
        loop {
            let at = rest.find('"')?;
            out.push_str(&rest[..at]);
            *rest = &rest[at + 1..];
            match rest.strip_prefix('"') {
                Some(after) => {
                    out.push('"');
                    *rest = after;
                }
                None => return Some(out),
            }
        }
    }
    fn list(rest: &mut &str, separator: &str) -> Option<Vec<(String, bool)>> {
        let mut out = Vec::new();
        loop {
            let term = string(rest)?;
            let star = rest.starts_with('*');
            if star {
                *rest = &rest[1..];
            }
            out.push((term, star));
            match rest.strip_prefix(separator) {
                Some(after) if after.starts_with('"') => *rest = after,
                _ => return Some(out),
            }
        }
    }
    let mut rest = text;
    let fields = match rest.strip_prefix('{') {
        Some(after) => {
            rest = after;
            let names = list(&mut rest, " ")?;
            rest = rest.strip_prefix("} : ")?;
            Some(names.into_iter().map(|(n, _)| n).collect())
        }
        None => None,
    };
    rest = rest.strip_prefix('(')?;
    let (must, not) = if let Some(after) = rest.strip_prefix('(') {
        rest = after;
        let must = list(&mut rest, " ")?;
        rest = rest.strip_prefix(") NOT (")?;
        let not = list(&mut rest, " OR ")?;
        if not.iter().any(|(_, star)| *star) {
            return None;
        }
        rest = rest.strip_prefix(')')?;
        (must, not.into_iter().map(|(t, _)| t).collect())
    } else {
        (list(&mut rest, " ")?, Vec::new())
    };
    (rest == ")").then_some((fields, must, not))
}

/// A piece of a text as in the property of `search_text.rs`, with control characters and long words.
fn piece() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => "[^\\x00]{1,6}",
        1 => "[\\x01-\\x1f\\x7f]{1,3}",
        1 => "[a-z]{40,90}",
        2 => Just("\"".to_owned()),
        2 => Just("-".to_owned()),
        3 => prop::sample::select(vec![" ", "  ", "\t", "\n", "\u{3000}"]).prop_map(str::to_owned),
        3 => prop::sample::select(vec!["AND", "OR", "NOT", "NEAR", "*", "^", ":", "(", ")", "{", "}", "fox", "!!!", "\"  \""])
            .prop_map(str::to_owned),
    ]
}

fn text() -> impl Strategy<Value = String> {
    prop::collection::vec(piece(), 0..30).prop_map(|pieces| {
        let mut text = String::new();
        for c in pieces.concat().chars() {
            if text.len() + c.len_utf8() > MAX_SEARCH_TEXT_BYTES {
                break;
            }
            text.push(c);
        }
        text
    })
}

/// A term built with no reading: any text with no NUL (also `"`, white space only and control characters).
fn term() -> impl Strategy<Value = Term> {
    let text = prop_oneof![
        3 => "[^\\x00]{1,12}",
        1 => "[^\\x00]{100,200}",
        2 => prop::sample::select(vec!["\"", "\"\"", "a\"b", "  ", "!!!", "\u{1}\u{7f}", "NEAR(", "*", "} : (", ") NOT ("])
            .prop_map(str::to_owned),
    ];
    (text, any::<bool>()).prop_map(|(text, prefix)| Term { text, prefix })
}

fn direct_query() -> impl Strategy<Value = SearchQuery> {
    let fields = prop::sample::select(vec![None, Some(vec!["title"]), Some(vec!["body"]), Some(vec!["body", "title"])]);
    (prop::collection::vec(term(), 1..5), prop::collection::vec(term(), 0..4), fields).prop_map(|(mut terms, excluded, fields)| {
        let last = terms.len() - 1;
        for term in &mut terms[..last] {
            term.prefix = false;
        }
        let excluded = excluded.into_iter().map(|t| Term { prefix: false, ..t }).collect();
        SearchQuery { terms, excluded, fields: fields.map(|f| f.into_iter().map(str::to_owned).collect()) }
    })
}

/// A query from a random text (`None` when the reading refuses it), or a query built with no reading.
fn any_query() -> impl Strategy<Value = (bool, Option<SearchQuery>)> {
    prop_oneof![
        (text(), any::<bool>()).prop_map(|(text, prefix)| (true, read_text(&text, prefix).ok())),
        direct_query().prop_map(|q| (false, Some(q))),
    ]
}

#[test]
fn any_query_runs_with_no_error() {
    for (analyzer, prefix_index) in [(Analyzer::Words, true), (Analyzer::English, false), (Analyzer::Trigram, false)] {
        let index = index(analyzer, prefix_index);
        let conn = database(&index);
        for (id, title, body) in
            [("a", "the quick fox", "AND NEAR(x) \"quoted\" *"), ("b", "東京都 Ünïcödé", "!!! zz ox"), ("c", "", "fox fox")]
        {
            conn.execute(r#"INSERT INTO "notes_notes"("id", "title", "body") VALUES (?, ?, ?)"#, (id, title, body)).unwrap();
        }
        let counts: [AtomicUsize; 3] = Default::default();
        let [ran, from_text, direct] = &counts;
        let config = Config {
            cases: 1000,
            source_file: Some(file!()),
            failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
            ..Config::default()
        };
        TestRunner::new(config)
            .run(&any_query(), |(read, query)| {
                let Some(query) = query.filter(SearchQuery::has_term) else { return Ok(()) };
                let star = analyzer != Analyzer::Trigram;
                for scope in [Scope::All, Scope::Ids] {
                    let sql = engine().condition(TABLE, &index, &query, scope);
                    // Every value is bound: the SQL text is the same for each query.
                    let fixed = engine().condition(TABLE, &index, &read_text("x", false).unwrap(), scope);
                    prop_assert_eq!(&sql.text, &fixed.text);
                    let [Scalar::Text(match_text)] = sql.params.as_slice() else {
                        return Err(TestCaseError::fail("the condition binds one text"));
                    };
                    // No character outside an FTS5 string is an operator that the user wrote.
                    let parsed = parse_match(match_text);
                    let expected_terms: Vec<(String, bool)> = query.terms.iter().map(|t| (t.text.clone(), star && t.prefix)).collect();
                    let expected_not: Vec<String> = query.excluded.iter().map(|t| t.text.clone()).collect();
                    prop_assert_eq!(parsed, Some((query.fields.clone(), expected_terms, expected_not)), "{:?}", match_text);
                    let statement = format!(r#"SELECT count(*) FROM "notes_notes" AS r WHERE {}"#, sql.text);
                    let count = conn.query_row(&statement, params_from_iter(&sql.params), |r| r.get::<_, i64>(0));
                    prop_assert!(count.is_ok(), "{:?}: {:?}", match_text, count);
                }
                for field in ["title", "body"] {
                    let snippet = engine().snippet(TABLE, &index, &query, field, 64);
                    let statement = format!(r#"SELECT {} FROM "notes_notes" AS r"#, snippet.text);
                    let mut prepared = conn.prepare(&statement).map_err(|e| TestCaseError::fail(e.to_string()))?;
                    let rows = prepared
                        .query_map(params_from_iter(&snippet.params), |r| r.get::<_, Option<String>>(0))
                        .and_then(Iterator::collect::<Result<Vec<_>, _>>);
                    prop_assert!(rows.is_ok(), "{:?}", rows);
                }
                ran.fetch_add(1, Ordering::Relaxed);
                if read { from_text } else { direct }.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .unwrap();
        let counts = counts.map(AtomicUsize::into_inner);
        assert!(counts[0] > 500 && counts[1] > 0 && counts[2] > 0, "{analyzer:?}: ran, from a text, direct: {counts:?}");
    }
}
