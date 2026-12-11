//! A model of the match of spec section 8.2, for text whose words are the letters `a` to `f` with single spaces
//! (`search_differential.rs`). It knows no FTS5: it splits at spaces (`words`, `english`) or looks for a
//! substring (`trigram`).
use std::collections::BTreeMap;

use ferrobase_data::{Analyzer, SearchIndex, SearchQuery, Term};

/// True when the row matches the query, by the rules of spec section 8.2, for text whose words are letters `a` to `f` with single spaces.
pub fn matches(fields: &BTreeMap<String, Option<String>>, index: &SearchIndex, query: &SearchQuery) -> bool {
    let searched: Vec<&String> = match &query.fields {
        Some(fields) => fields.iter().collect(),
        None => index.fields.iter().collect(),
    };
    // A NULL field matches nothing.
    let values: Vec<&str> = searched.iter().filter_map(|field| fields.get(*field).and_then(|value| value.as_deref())).collect();
    let found = |term: &Term| values.iter().any(|value| term_matches(value, term, index.analyzer));
    query.terms.iter().all(found) && !query.excluded.iter().any(found)
}

/// True when one field value holds the term.
fn term_matches(value: &str, term: &Term, analyzer: Analyzer) -> bool {
    if analyzer == Analyzer::Trigram {
        return value.contains(term.text.as_str());
    }
    let tokens: Vec<&str> = value.split(' ').filter(|token| !token.is_empty()).collect();
    let words: Vec<&str> = term.text.split(' ').filter(|word| !word.is_empty()).collect();
    let Some(last) = words.len().checked_sub(1) else { return false };
    tokens.windows(words.len()).any(|place| {
        place.iter().zip(&words).enumerate().all(
            |(at, (token, word))| {
                if at == last && term.prefix { token.starts_with(word) } else { token == word }
            },
        )
    })
}
