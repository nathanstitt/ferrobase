//! Stack traces of server code through the source map of the bundle (spec 12.3). A QuickJS frame is
//! `    at name (server/index.js:8:15)` or `    at server/index.js:8:15`, with lines and columns from 1; the map gives
//! the TypeScript file (relative to the app), its line and its column.
use crate::LoadError;
use crate::engine::ENTRY;

/// One token of the map: a place of the bundle and, when it has one, its place in a source.
#[derive(Debug, Clone, Copy)]
struct Token {
    /// The column in the bundle, from 0.
    column: u32,
    /// The source, its line and its column, from 0.
    source: Option<(u32, u32, u32)>,
}

/// The source map of one generation.
#[derive(Debug)]
pub struct StackMap {
    sources: Vec<String>,
    /// The tokens of each line of the bundle, in column order.
    lines: Vec<Vec<Token>>,
    /// For each line of the bundle, its characters that are wider in UTF-8 than in UTF-16: (the byte offset after the
    /// character, the excess of bytes over UTF-16 units up to that offset), in order. Empty with no bundle text.
    wide: Vec<Vec<(u32, u32)>>,
}

impl StackMap {
    /// Reads the source map `map` of the bundle text `code`. QuickJS gives a column in bytes of UTF-8 and the map
    /// counts UTF-16 units: the text of each line converts one to the other.
    ///
    /// # Errors
    ///
    /// `LoadError::SourceMap` when the map does not parse.
    pub fn for_bundle(code: &str, map: &str) -> Result<StackMap, LoadError> {
        let mut parsed = StackMap::parse(map)?;
        parsed.wide = code.split('\n').map(wide_characters).collect();
        Ok(parsed)
    }

    /// Reads the source map `map` (JSON text, version 3) with no bundle text: a column of a frame is used as a UTF-16
    /// column, which is correct only for a bundle of ASCII text ([`StackMap::for_bundle`] converts it).
    ///
    /// # Errors
    ///
    /// `LoadError::SourceMap` when the map does not parse.
    pub fn parse(map: &str) -> Result<StackMap, LoadError> {
        let parsed = oxc_sourcemap::SourceMap::from_json_string(map).map_err(|error| LoadError::SourceMap(format!("{error:?}")))?;
        let sources = parsed.get_sources().map(str::to_string).collect();
        let mut lines: Vec<Vec<Token>> = Vec::new();
        for token in parsed.get_tokens() {
            let Ok(line) = usize::try_from(token.get_dst_line()) else { continue };
            if lines.len() <= line {
                lines.resize_with(line + 1, Vec::new);
            }
            let source = token.get_source_id().map(|source| (source, token.get_src_line(), token.get_src_col()));
            lines[line].push(Token { column: token.get_dst_col(), source });
        }
        for tokens in &mut lines {
            tokens.sort_by_key(|token| token.column);
        }
        Ok(StackMap { sources, lines, wide: Vec::new() })
    }

    /// Maps each frame of a QuickJS stack. A frame with no mapping stays as it is.
    #[must_use]
    pub fn map_stack(&self, stack: &str) -> String {
        stack.split('\n').map(|line| self.map_frame(line)).collect::<Vec<_>>().join("\n")
    }

    /// Maps one `file:line:column` position.
    #[must_use]
    pub fn map_position(&self, position: &str) -> String {
        self.mapped(position).unwrap_or_else(|| position.to_string())
    }

    /// The frame `line` with its position mapped; a line that is not a frame, or a position with no mapping, as it is.
    fn map_frame(&self, line: &str) -> String {
        let body = line.trim_start();
        let Some(rest) = body.strip_prefix("at ") else { return line.to_string() };
        let indent = &line[..line.len() - body.len()];
        // `name (position)`: the position is in the last brackets, so that a name with brackets cannot move it.
        if let Some(inner) = rest.strip_suffix(')')
            && let Some((name, position)) = inner.rsplit_once(" (")
        {
            return match self.mapped(position) {
                Some(mapped) => format!("{indent}at {name} ({mapped})"),
                None => line.to_string(),
            };
        }
        match self.mapped(rest) {
            Some(mapped) => format!("{indent}at {mapped}"),
            None => line.to_string(),
        }
    }

    /// The source position of a bundle position `server/index.js:<line>:<column>`, when the lookup gives a token with
    /// a source: the greatest token of the line at or before the column.
    fn mapped(&self, position: &str) -> Option<String> {
        let mut parts = position.rsplitn(3, ':');
        let column: u32 = parts.next()?.parse().ok()?;
        let line: usize = parts.next()?.parse().ok()?;
        if parts.next()? != ENTRY {
            return None;
        }
        let index = line.checked_sub(1)?;
        let tokens = self.lines.get(index)?;
        let column = self.utf16_column(index, column.checked_sub(1)?);
        let at = tokens.partition_point(|token| token.column <= column).checked_sub(1)?;
        let (source, source_line, source_column) = tokens[at].source?;
        let file = self.sources.get(usize::try_from(source).ok()?)?;
        Some(format!("{file}:{}:{}", u64::from(source_line) + 1, u64::from(source_column) + 1))
    }

    /// The UTF-16 column (from 0) of the byte column `bytes` (from 0) of the line `line` (from 0) of the bundle.
    fn utf16_column(&self, line: usize, bytes: u32) -> u32 {
        let Some(wide) = self.wide.get(line) else { return bytes };
        let before = wide.partition_point(|(end, _)| *end <= bytes);
        before.checked_sub(1).map_or(bytes, |at| bytes.saturating_sub(wide[at].1))
    }
}

/// The characters of `line` that take more bytes of UTF-8 than units of UTF-16, as (the byte offset after the
/// character, the excess up to there).
fn wide_characters(line: &str) -> Vec<(u32, u32)> {
    let mut excess = 0_u32;
    let mut wide = Vec::new();
    for (at, character) in line.char_indices() {
        let more = character.len_utf8().saturating_sub(character.len_utf16());
        if more > 0 {
            excess = excess.saturating_add(u32::try_from(more).unwrap_or(u32::MAX));
            let end = u32::try_from(at + character.len_utf8()).unwrap_or(u32::MAX);
            wide.push((end, excess));
        }
    }
    wide
}

/// The text of a load that threw (`LoadError::Bundle`: the message and the stack), mapped by `map`; `None` for another
/// error, which has no stack.
pub(crate) fn load_stack(map: Option<&StackMap>, error: &LoadError) -> Option<String> {
    match error {
        LoadError::Bundle(text) => Some(map_stack(map, text)),
        _ => None,
    }
}

/// `stack` mapped by `map`, or as it is with no map (a bundle with no map, as in a test).
pub(crate) fn map_stack(map: Option<&StackMap>, stack: &str) -> String {
    map.map_or_else(|| stack.to_string(), |map| map.map_stack(stack))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A map of `server/index.js` whose line 1 (from column 0) and line 2 (from column 4) come from `server/lib/a.ts`
    /// lines 3 and 7, and whose line 3 has a token with no source.
    const MAP: &str = r#"{"version":3,"sources":["server/lib/a.ts"],"names":[],"mappings":"AAEA;IAIA;A"}"#;

    #[test]
    fn a_mapped_frame_keeps_its_name_and_gets_the_source_position() {
        let map = StackMap::parse(MAP).unwrap();
        assert_eq!(map.map_stack("    at first (server/index.js:1:5)"), "    at first (server/lib/a.ts:3:1)");
        assert_eq!(map.map_stack("    at server/index.js:2:9"), "    at server/lib/a.ts:7:1");
        assert_eq!(map.map_position("server/index.js:2:5"), "server/lib/a.ts:7:1");
    }

    #[test]
    fn a_frame_with_no_mapping_stays_as_it_is() {
        let map = StackMap::parse(MAP).unwrap();
        let stack = [
            "Error: deep",
            "    at map (native)",
            "    at other (lib/other.js:1:1)",
            "    at runCall (ferrobase:server:898:35)",
            // Before the first token of its line, a line with a token that has no source, a line with no token.
            "    at early (server/index.js:2:2)",
            "    at sourceless (server/index.js:3:1)",
            "    at far (server/index.js:40:1)",
            "    at odd (server/index.js:x:1)",
        ]
        .join("\n");
        assert_eq!(map.map_stack(&stack), stack);
        assert_eq!(map.map_position("lib/other.js:1:1"), "lib/other.js:1:1");
    }
}
