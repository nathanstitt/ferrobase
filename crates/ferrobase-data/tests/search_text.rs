//! The reading of the text that a user types (spec section 8.2).
//!
//! `tests/fixtures/search-texts.json` is shared with the TypeScript client (it reads `text` and `hasTerm`).
//! A row holds `text` and `prefix`, then the result: `terms`, `excluded` and `hasTerm`, or `error`.
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrobase_data::search::{MAX_SEARCH_TERMS, MAX_SEARCH_TEXT_BYTES, SearchError, SearchQuery, Term, read_text};
use proptest::prelude::*;
use proptest::test_runner::{Config, FileFailurePersistence, TestRunner};
use serde_json::Value;

fn string<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_else(|| panic!("the row {row} has no string `{key}`"))
}

fn expected_terms(row: &Value) -> Vec<Term> {
    let list = row["terms"].as_array().unwrap_or_else(|| panic!("the row {row} has no `terms`"));
    list.iter()
        .map(|term| Term {
            text: string(term, "text").to_owned(),
            prefix: term["prefix"].as_bool().unwrap_or_else(|| panic!("the term {term} has no `prefix`")),
        })
        .collect()
}

fn expected_excluded(row: &Value) -> Vec<Term> {
    let list = row["excluded"].as_array().unwrap_or_else(|| panic!("the row {row} has no `excluded`"));
    list.iter()
        .map(|text| Term {
            text: text.as_str().unwrap_or_else(|| panic!("the row {row} has an excluded term that is not a string")).to_owned(),
            prefix: false,
        })
        .collect()
}

fn error_name(error: &SearchError) -> &'static str {
    match error {
        SearchError::TextTooLong { .. } => "text_too_long",
        SearchError::Nul => "nul",
        SearchError::TooManyTerms { .. } => "too_many_terms",
        _ => "another error",
    }
}

#[test]
fn each_fixture_row_reads_as_the_fixture_says() {
    let rows: Vec<Value> = serde_json::from_str(include_str!("fixtures/search-texts.json")).unwrap();
    let (mut read, mut refused) = (0, 0);
    for row in &rows {
        let text = string(row, "text");
        let prefix = row["prefix"].as_bool().unwrap_or_else(|| panic!("the row {row} has no `prefix`"));
        let result = read_text(text, prefix);
        if let Some(error) = row.get("error") {
            let found = result.as_ref().map_err(error_name);
            assert_eq!(found.err(), error.as_str(), "the text {text:?}");
            refused += 1;
            continue;
        }
        let query = result.unwrap_or_else(|e| panic!("the text {text:?} is refused: {e}"));
        assert_eq!(query.terms, expected_terms(row), "the terms of {text:?}");
        assert_eq!(query.excluded, expected_excluded(row), "the excluded terms of {text:?}");
        assert_eq!(query.fields, None, "the fields of {text:?}");
        assert_eq!(Some(query.has_term()), row["hasTerm"].as_bool(), "has_term of {text:?}");
        read += 1;
    }
    assert!(read > 0 && refused > 0, "read {read}, refused {refused}");
    // The fixture holds the texts at the byte limit and one byte over it.
    let lengths: Vec<usize> = rows.iter().map(|row| string(row, "text").len()).collect();
    assert!(lengths.contains(&MAX_SEARCH_TEXT_BYTES), "no text of {MAX_SEARCH_TEXT_BYTES} bytes");
    assert!(lengths.contains(&(MAX_SEARCH_TEXT_BYTES + 1)), "no text of {} bytes", MAX_SEARCH_TEXT_BYTES + 1);
}

/// One piece of a random text: random Unicode, a double quote, a `-`, white space, or a word that is an
/// operator in the FTS5 query language.
fn piece() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => "[^\\x00]{1,6}",
        2 => Just("\"".to_owned()),
        2 => Just("-".to_owned()),
        3 => prop::sample::select(vec![" ", "  ", "\t", "\n", "\u{3000}", "\u{a0}"]).prop_map(str::to_owned),
        3 => prop::sample::select(vec!["AND", "OR", "NOT", "NEAR", "*", "^", ":", "(", ")", "{", "}", "fox"]).prop_map(str::to_owned),
    ]
}

/// A text of at most `MAX_SEARCH_TEXT_BYTES` bytes with no NUL, cut at a character boundary.
fn text() -> impl Strategy<Value = String> {
    // Up to 80 pieces, so that some texts have more than `MAX_SEARCH_TERMS` terms.
    prop::collection::vec(piece(), 0..80).prop_map(|pieces| {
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

#[test]
fn any_text_reads_or_has_too_many_terms() {
    let config = Config {
        cases: 2000,
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..Config::default()
    };
    let counts: [AtomicUsize; 6] = Default::default();
    let [ok, too_many, with_prefix, with_excluded, no_term, operator_word] = &counts;
    TestRunner::new(config)
        .run(&(text(), any::<bool>()), |(text, prefix)| {
            let query = match read_text(&text, prefix) {
                Ok(query) => query,
                Err(SearchError::TooManyTerms { limit }) => {
                    prop_assert_eq!(limit, MAX_SEARCH_TERMS);
                    too_many.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                Err(e) => return Err(TestCaseError::fail(format!("the text {text:?} is refused: {e}"))),
            };
            ok.fetch_add(1, Ordering::Relaxed);
            prop_assert!(query.terms.len() + query.excluded.len() <= MAX_SEARCH_TERMS);
            prop_assert_eq!(query.has_term(), !query.terms.is_empty());
            prop_assert_eq!(&query.fields, &None);
            for term in query.terms.iter().chain(&query.excluded) {
                prop_assert!(!term.text.is_empty(), "an empty term from {:?}", text);
                prop_assert!(!term.text.contains('"'), "the term {:?} from {:?} holds a double quote", term.text, text);
                // Each term is a part of the text that the user typed: the reading adds and changes no character.
                prop_assert!(text.contains(&term.text), "the term {:?} is not in {:?}", term.text, text);
            }
            prop_assert!(query.excluded.iter().all(|term| !term.prefix));
            let before_last = query.terms.len().saturating_sub(1);
            prop_assert!(query.terms[..before_last].iter().all(|term| !term.prefix), "a prefix term before the last in {:?}", text);
            if query.terms.iter().any(|term| term.prefix) {
                prop_assert!(prefix);
                with_prefix.fetch_add(1, Ordering::Relaxed);
            }
            if !query.excluded.is_empty() {
                with_excluded.fetch_add(1, Ordering::Relaxed);
            }
            if !query.has_term() {
                no_term.fetch_add(1, Ordering::Relaxed);
            }
            if query.terms.iter().any(|term| ["AND", "OR", "NOT", "NEAR", "*"].contains(&term.text.as_str())) {
                operator_word.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        })
        .unwrap();
    let counts = counts.map(AtomicUsize::into_inner);
    assert!(counts.iter().all(|&n| n > 0), "ok, too many terms, prefix, excluded, no term, operator word: {counts:?}");
}

#[test]
fn debug_and_errors_hold_no_search_text() {
    let secret = "zebra";
    let query: SearchQuery = read_text("zebra-secret", true).unwrap();
    assert_eq!(query.terms.len(), 1);
    let excluded = read_text("fox -zebra-secret", false).unwrap();
    assert_eq!(excluded.excluded.len(), 1);
    for shown in [format!("{query:?}"), format!("{excluded:?}")] {
        assert!(!shown.contains(secret), "{shown}");
    }
    for term in query.terms.iter().chain(&excluded.terms).chain(&excluded.excluded) {
        let shown = format!("{term:?}");
        assert!(!shown.contains(secret), "{shown}");
    }
    assert_eq!(format!("{:?}", query.terms[0]), "Term { chars: 12, prefix: true }");
    assert_eq!(format!("{excluded:?}"), "SearchQuery { terms: 1, excluded: 1, fields: None }");

    let errors = [
        read_text(&"zebra-secret ".repeat(20), false),
        read_text(&vec!["zebra-secret"; MAX_SEARCH_TERMS + 1].join(" "), false),
        read_text("zebra\0secret", false),
    ];
    let names: Vec<&str> = errors.iter().map(|result| result.as_ref().map_err(error_name).err().unwrap_or("ok")).collect();
    assert_eq!(names, ["text_too_long", "too_many_terms", "nul"]);
    for error in errors.iter().filter_map(|result| result.as_ref().err()) {
        for shown in [error.to_string(), format!("{error:?}")] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
}
