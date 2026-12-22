//! Stack traces of server code through the source maps of the bundle (spec 12.3). A QuickJS frame is
//! `    at name (server/notes.js:8:15)` or `    at server/notes.js:8:15`, with lines and columns from 1; the map of that
//! module gives the TypeScript file (relative to the app), its line and its column. Each module of the bundle has its
//! own map.
use std::collections::BTreeMap;

use crate::LoadError;
use crate::error::escape_control;

/// The largest source map that a pool reads: 16 MiB (the spec names no size; review 5 of 3a, item 5).
pub const MAX_MAP_BYTES: usize = 16 * 1024 * 1024;

/// The most tokens of a map for each byte of its bundle (review 6 of 3a, item 3): a map with more maps nothing, so that
/// the tokens that a pool holds stay in proportion to the bundle.
pub const MAX_TOKENS_PER_BYTE: usize = 4;

/// One token of the map: a place of the bundle and, when it has one, its place in a source.
#[derive(Debug, Clone, Copy)]
struct Token {
    /// The line in the bundle, from 0.
    line: u32,
    /// The column in the bundle, from 0.
    column: u32,
    /// The source, its line and its column, from 0.
    source: Option<(u32, u32, u32)>,
}

/// The source maps of one generation: one for each module of the bundle that has one.
#[derive(Debug, Default)]
pub struct StackMap {
    modules: BTreeMap<String, ModuleMap>,
}

/// The source map of one module.
#[derive(Debug)]
struct ModuleMap {
    /// The name of each source as a stack shows it: escaped, and the file name alone for an absolute path.
    sources: Vec<String>,
    /// The tokens, in the order of their line and column: a line with no token costs nothing.
    tokens: Vec<Token>,
    /// The lines of the module (from 0) with characters that are wider in UTF-8 than in UTF-16, and for each such
    /// character: (the byte offset after it, the excess of bytes over UTF-16 units up to that offset), in order. Empty
    /// with no module text.
    wide: BTreeMap<usize, Vec<(u32, u32)>>,
}

impl StackMap {
    /// The maps of the modules of `bundle` for its runtimes: `None` for a bundle with no map. A module with a map larger
    /// than [`MAX_MAP_BYTES`] has no map here: its stacks stay unmapped, and one `warn` event `source_map_too_large`
    /// names its size (the ruling after review 5 of 3a).
    ///
    /// # Errors
    ///
    /// As [`StackMap::for_bundle`], for a map that is not too large.
    pub fn of_bundle(bundle: &crate::Bundle) -> Result<Option<StackMap>, LoadError> {
        let mut modules = BTreeMap::new();
        for module in &bundle.modules {
            let Some(map) = module.map.as_deref() else { continue };
            if map.len() > MAX_MAP_BYTES {
                tracing::warn!(
                    bytes = map.len(),
                    limit = MAX_MAP_BYTES,
                    "source_map_too_large: the source map of the server bundle is larger than the limit; stack traces are not mapped"
                );
                continue;
            }
            let parsed = oxc_sourcemap::SourceMap::from_json_string(map).map_err(|error| LoadError::SourceMap(format!("{error:?}")))?;
            let (tokens, limit) = (parsed.get_tokens().count(), module.code.len().saturating_mul(MAX_TOKENS_PER_BYTE));
            drop(parsed);
            if tokens > limit {
                tracing::warn!(
                    tokens,
                    limit,
                    "source_map_too_large: the source map of the server bundle has more tokens than the limit for its bundle; stack traces are not mapped"
                );
                continue;
            }
            modules.insert(module.name.clone(), ModuleMap::for_module(&module.code, map)?);
        }
        Ok((!modules.is_empty()).then_some(StackMap { modules }))
    }

    /// Reads the source map `map` of the module `module`, whose text is `code`. QuickJS gives a column in bytes of UTF-8
    /// and the map counts UTF-16 units: the text of each line converts one to the other.
    ///
    /// # Errors
    ///
    /// `LoadError::SourceMap` when the map does not parse, is larger than [`MAX_MAP_BYTES`], or has a token on a line
    /// that the module does not have.
    pub fn for_bundle(module: &str, code: &str, map: &str) -> Result<StackMap, LoadError> {
        Ok(StackMap { modules: BTreeMap::from([(module.to_string(), ModuleMap::for_module(code, map)?)]) })
    }

    /// Reads the source map `map` (JSON text, version 3) of the module `module`, with no module text: a column of a frame
    /// is used as a UTF-16 column, which is correct only for a module of ASCII text ([`StackMap::for_bundle`] converts
    /// it). The `sourceRoot` of the map is not used.
    ///
    /// # Errors
    ///
    /// `LoadError::SourceMap` when the map does not parse or is larger than [`MAX_MAP_BYTES`].
    pub fn parse(module: &str, map: &str) -> Result<StackMap, LoadError> {
        Ok(StackMap { modules: BTreeMap::from([(module.to_string(), ModuleMap::parse(map)?)]) })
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

    /// The source position of a bundle position `<module>:<line>:<column>`, when the map of that module gives a token
    /// with a source.
    fn mapped(&self, position: &str) -> Option<String> {
        let mut parts = position.rsplitn(3, ':');
        let column: u32 = parts.next()?.parse().ok()?;
        let line: usize = parts.next()?.parse().ok()?;
        self.modules.get(parts.next()?)?.mapped(line, column)
    }

    /// The entries that the maps keep for their lines.
    #[cfg(test)]
    fn stored_entries(&self) -> usize {
        self.modules.values().map(|map| map.tokens.len() + map.wide.len()).sum()
    }

    /// The number of tokens of the maps.
    #[cfg(test)]
    fn token_count(&self) -> usize {
        self.modules.values().map(|map| map.tokens.len()).sum()
    }
}

impl ModuleMap {
    /// Reads the source map `map` of the module text `code`.
    fn for_module(code: &str, map: &str) -> Result<ModuleMap, LoadError> {
        let mut parsed = ModuleMap::parse(map)?;
        let lines = code.split('\n').count();
        if let Some(last) = parsed.tokens.last()
            && usize::try_from(last.line).map_or(true, |line| line >= lines)
        {
            return Err(LoadError::SourceMap(format!(
                "the map has a token on line {} of the bundle, which has {lines} lines",
                u64::from(last.line) + 1
            )));
        }
        parsed.wide = code
            .split('\n')
            .enumerate()
            .filter_map(|(line, text)| {
                let wide = wide_characters(text);
                (!wide.is_empty()).then_some((line, wide))
            })
            .collect();
        Ok(parsed)
    }

    /// Reads the source map `map` (JSON text, version 3) with no module text. The `sourceRoot` of the map is not used.
    fn parse(map: &str) -> Result<ModuleMap, LoadError> {
        if map.len() > MAX_MAP_BYTES {
            return Err(LoadError::SourceMap(format!("the map is {} bytes, more than the limit of {MAX_MAP_BYTES} bytes", map.len())));
        }
        let parsed = oxc_sourcemap::SourceMap::from_json_string(map).map_err(|error| LoadError::SourceMap(format!("{error:?}")))?;
        let sources = parsed.get_sources().map(shown_source).collect();
        let mut tokens: Vec<Token> = parsed
            .get_tokens()
            .map(|token| Token {
                line: token.get_dst_line(),
                column: token.get_dst_col(),
                source: token.get_source_id().map(|source| (source, token.get_src_line(), token.get_src_col())),
            })
            .collect();
        tokens.sort_by_key(|token| (token.line, token.column));
        Ok(ModuleMap { sources, tokens, wide: BTreeMap::new() })
    }

    /// The source position of the module position `line:column` (from 1), when the lookup gives a token with a source:
    /// the greatest token of the line at or before the column.
    fn mapped(&self, line: usize, column: u32) -> Option<String> {
        let index = line.checked_sub(1)?;
        let line = u32::try_from(index).ok()?;
        let column = self.utf16_column(index, column.checked_sub(1)?);
        let at = self.tokens.partition_point(|token| (token.line, token.column) <= (line, column)).checked_sub(1)?;
        let token = self.tokens.get(at).filter(|token| token.line == line)?;
        let (source, source_line, source_column) = token.source?;
        let file = self.sources.get(usize::try_from(source).ok()?)?;
        Some(format!("{file}:{}:{}", u64::from(source_line) + 1, u64::from(source_column) + 1))
    }

    /// The UTF-16 column (from 0) of the byte column `bytes` (from 0) of the line `line` (from 0) of the bundle.
    fn utf16_column(&self, line: usize, bytes: u32) -> u32 {
        let Some(wide) = self.wide.get(&line) else { return bytes };
        let before = wide.partition_point(|(end, _)| *end <= bytes);
        before.checked_sub(1).map_or(bytes, |at| bytes.saturating_sub(wide[at].1))
    }
}

/// The name of the source `name` as a stack shows it: the file name alone for an absolute path (a map that
/// `ferrobase build` did not make can name a path of another machine), with its control characters escaped (a name
/// cannot break or forge a line of the log).
fn shown_source(name: &str) -> String {
    let drive = name.as_bytes().get(1..3).is_some_and(|after| after[0] == b':' && matches!(after[1], b'\\' | b'/'));
    let absolute = name.starts_with('/') || name.starts_with('\\') || name.contains("://") || drive;
    let shown = if absolute { name.rsplit(['/', '\\']).next().unwrap_or(name) } else { name };
    escape_control(shown, usize::MAX)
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
        LoadError::Package { error, .. } => load_stack(map, error),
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
        let map = StackMap::parse("server/index.js", MAP).unwrap();
        assert_eq!(map.map_stack("    at first (server/index.js:1:5)"), "    at first (server/lib/a.ts:3:1)");
        assert_eq!(map.map_stack("    at server/index.js:2:9"), "    at server/lib/a.ts:7:1");
        assert_eq!(map.map_position("server/index.js:2:5"), "server/lib/a.ts:7:1");
    }

    #[test]
    fn a_frame_with_no_mapping_stays_as_it_is() {
        let map = StackMap::parse("server/index.js", MAP).unwrap();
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

    /// Review 5 of 3a, item 5: a line of the bundle with no token costs nothing. Mutation: keep a list for each line
    /// (the code before the fix) → a million entries for one token.
    #[test]
    fn a_map_of_empty_lines_keeps_only_its_tokens() {
        let map = format!(r#"{{"version":3,"sources":["a.ts"],"names":[],"mappings":"{}AAAA"}}"#, ";".repeat(1_000_000));
        let code = "x\n".repeat(1_000_001);
        let parsed = StackMap::for_bundle("server/index.js", &code, &map).unwrap();
        assert_eq!(parsed.stored_entries(), 1);
        assert_eq!(parsed.map_position("server/index.js:1000001:1"), "a.ts:1:1");
    }

    /// Review 5 of 3a, item 5: a map with a token on a line that its bundle does not have, or larger than
    /// `MAX_MAP_BYTES`, is refused. The twins pass. Mutation: no check → the map is taken.
    #[test]
    fn a_map_with_more_lines_than_its_bundle_or_too_large_is_refused() {
        let three_lines = r#"{"version":3,"sources":["a.ts"],"names":[],"mappings":"AAAA;AACA;AACA"}"#;
        assert!(matches!(StackMap::for_bundle("server/index.js", "a\nb", three_lines), Err(LoadError::SourceMap(_))));
        assert!(StackMap::for_bundle("server/index.js", "a\nb\nc", three_lines).is_ok());
        let large = format!(r#"{{"version":3,"sources":["a.ts"],"names":[],"mappings":"{}AAAA"}}"#, ";".repeat(MAX_MAP_BYTES));
        assert!(matches!(StackMap::parse("server/index.js", &large), Err(LoadError::SourceMap(_))));
        let at_the_cap = format!(r#"{{"version":3,"sources":["a.ts"],"names":[],"mappings":"{}AAAA"}}"#, ";".repeat(MAX_MAP_BYTES - 100));
        assert!(StackMap::parse("server/index.js", &at_the_cap).is_ok());
    }

    /// Review 6 of 3a, item 3: a map with more than `MAX_TOKENS_PER_BYTE` tokens for each byte of its bundle maps
    /// nothing, with one `warn` event that names the count, as a map over the size cap does. The twin at the cap is
    /// read. Mutation: no token cap → the map of 2,000,001 tokens is read.
    #[test]
    fn a_map_with_too_many_tokens_for_its_bundle_maps_nothing_with_one_warn_event() {
        let tokens = |count: usize| {
            let mappings = vec!["A"; count].join(",");
            format!(r#"{{"version":3,"sources":["a.ts"],"names":[],"mappings":"{mappings}"}}"#)
        };
        let code = "x".repeat(500_000);
        let bundle = |map: String| crate::Bundle::single(ferrobase_data::PackageName::builtin(), code.clone(), Some(map), "b");
        let over = bundle(tokens(2_000_001));
        let (logs, read) = ferrobase_testlog::capture(|| StackMap::of_bundle(&over));
        assert!(matches!(read, Ok(None)), "the map was read: {:?}", read.map(|map| map.map(|map| map.token_count())));
        let warned = logs.events_named("source_map_too_large");
        assert_eq!(warned.len(), 1, "{:?}", logs.events);
        assert_eq!(warned[0].field("tokens"), Some("2000001"));
        let at = bundle(tokens(2_000_000));
        assert!(matches!(StackMap::of_bundle(&at), Ok(Some(_))));
    }

    /// Review 5 of 3a, item 6: a source name of a map with control characters is escaped, and an absolute source (or
    /// an absolute `sourceRoot`) shows its file name only. Mutation: the source name as the map gives it → a line feed
    /// and the absolute path are in the stack.
    #[test]
    fn a_source_name_is_escaped_and_an_absolute_path_shows_its_file_name_only() {
        let control = r#"{"version":3,"sources":["a\nFORGED level=ERROR \u001b[31m.ts"],"names":[],"mappings":"AAAA"}"#;
        let mapped = StackMap::parse("server/index.js", control).unwrap().map_stack("    at f (server/index.js:1:1)");
        assert_eq!(mapped, "    at f (a\\nFORGED level=ERROR \\u{1b}[31m.ts:1:1)");
        let absolute = r#"{"version":3,"sourceRoot":"/Users/builder/app/","sources":["/home/builder/secret/a.ts","C:\\work\\b.ts","lib/c.ts"],"names":[],"mappings":"AAAA;ACAA;ACAA"}"#;
        let map = StackMap::parse("server/index.js", absolute).unwrap();
        assert_eq!(map.map_position("server/index.js:1:1"), "a.ts:1:1");
        assert_eq!(map.map_position("server/index.js:2:1"), "b.ts:1:1");
        // A relative source stays as it is, with no `sourceRoot`.
        assert_eq!(map.map_position("server/index.js:3:1"), "lib/c.ts:1:1");
    }
}
