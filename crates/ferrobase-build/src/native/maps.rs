//! The map chain of the native dev build (stage 3, fact N6): the maps of the SWC steps of the native plugin, which the
//! plugin joins with the map of React Compiler and gives to Rolldown from its `transform` hook, and the map of the
//! lowering step, which [`lowered_map`] joins with Rolldown's map of the chunk.
use oxc_sourcemap::{SourceMap, Token};

use crate::error::BuildError;

/// An owned source map.
pub(crate) type Map = SourceMap<'static>;

/// The step name of an error of a map.
const STEP: &str = "source-map";

/// The text of a step and its map from the text before the step (`None`: the step did not change the text).
#[derive(Debug)]
pub(crate) struct Stepped {
    /// The text after the step.
    pub code: String,
    /// The map from `code` to the text before the step.
    pub map: Option<Map>,
}

/// Joins the map of a later step with the map of the step before it: the result maps the text after the later step to
/// the text before the earlier step. A `None` is a step that did not change the text.
pub(crate) fn join(earlier: Option<&Map>, later: Option<&Map>) -> Option<Map> {
    match (earlier, later) {
        (Some(earlier), Some(later)) => Some(rolldown_sourcemap::collapse_sourcemaps(&[earlier, later])),
        (Some(only), None) | (None, Some(only)) => Some(only.clone()),
        (None, None) => None,
    }
}

/// `map` with `lines` lines more before the first line of its text: each generated line moves down by `lines`.
pub(crate) fn add_lines(map: Map, lines: u32) -> Map {
    if lines == 0 {
        return map;
    }
    let mut parts = map.into_parts();
    for token in &mut parts.tokens {
        *token = Token::new(
            token.get_dst_line() + lines,
            token.get_dst_col(),
            token.get_src_line(),
            token.get_src_col(),
            token.get_source_id(),
            token.get_name_id(),
        );
    }
    // The chunk boundaries describe the tokens before the move.
    parts.token_chunks = None;
    SourceMap::from_parts(parts)
}

/// Reads the JSON text of a map.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `source-map` when `json` is not a source map.
pub(crate) fn parse(json: &str, file: &str) -> Result<Map, BuildError> {
    SourceMap::from_json_string(json).map(SourceMap::into_owned).map_err(|error| BuildError::NativeTransform {
        step: STEP,
        file: file.to_string(),
        reason: format!("the source map cannot be read: {error}"),
    })
}

/// The map of the lowered text: the map of the lowering step joined with the map of the chunk. `head_lines` lines are
/// added before the first line (spec 8, ESM form: the head line and the notice line, so 2 for a bundle; 0 for a patch,
/// which has neither).
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `source-map` when `chunk_map` is not a source map.
pub(crate) fn lowered_map(chunk_map: &str, lowering: &Map, head_lines: u32) -> Result<String, BuildError> {
    let chunk = parse(chunk_map, "bundle.js")?;
    let joined = rolldown_sourcemap::collapse_sourcemaps(&[&chunk, lowering]);
    Ok(add_lines(joined, head_lines).to_json_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A map of one source `a.js` with the tokens `(dst line, dst column, src line, src column)`.
    fn map(tokens: &[(u32, u32, u32, u32)]) -> Map {
        let tokens: Vec<Token> = tokens.iter().map(|&(dl, dc, sl, sc)| Token::new(dl, dc, sl, sc, Some(0), None)).collect();
        SourceMap::new(None, vec![], None, vec!["a.js".into()], vec![], tokens.into_boxed_slice(), None)
    }

    fn lookup(map: &Map, line: u32, column: u32) -> (u32, u32) {
        let table = map.generate_lookup_table();
        let token = map.lookup_token(&table, line, column).unwrap();
        (token.get_src_line(), token.get_src_col())
    }

    #[test]
    fn a_join_maps_the_last_text_to_the_first() {
        // Step 1 moves line 0 to line 1; step 2 moves line 1 to line 3.
        let first = map(&[(1, 0, 0, 0)]);
        let second = map(&[(3, 0, 1, 0)]);
        let joined = join(Some(&first), Some(&second)).unwrap();
        assert_eq!(lookup(&joined, 3, 0), (0, 0));
        assert!(join(None, None).is_none());
        assert_eq!(lookup(&join(Some(&first), None).unwrap(), 1, 0), (0, 0));
        assert_eq!(lookup(&join(None, Some(&second)).unwrap(), 3, 0), (1, 0));
    }

    #[test]
    fn the_lowered_map_counts_the_head_lines() {
        let chunk = map(&[(4, 2, 10, 0)]).to_json_string();
        let lowering = map(&[(5, 6, 4, 2)]);
        let json = lowered_map(&chunk, &lowering, 2).unwrap();
        let lowered = parse(&json, "x").unwrap();
        assert_eq!(lookup(&lowered, 7, 6), (10, 0));
        assert!(lowered.get_tokens().all(|t| t.get_dst_line() >= 2));
        assert!(parse("not a map", "x").is_err());
    }
}
