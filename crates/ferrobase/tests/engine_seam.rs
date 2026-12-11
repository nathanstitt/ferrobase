//! The words of FTS5 are in the file of the FTS5 engine only (spec section 12): the rest of the product uses the
//! trait `SearchEngine`, so another engine replaces one file.
use std::fs;
use std::path::{Path, PathBuf};

const NEEDLES: [&str; 4] = [" MATCH ", "fts5(", "tokenize=", "snippet("];
const ENGINE_FILE: &str = "crates/ferrobase-data/src/search/fts5.rs";

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} cannot be read: {e}", dir.display()));
    for entry in entries {
        let path = entry.unwrap_or_else(|e| panic!("an entry of {} cannot be read: {e}", dir.display())).path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// True when `line` holds `needle` other than as the Rust method `SearchEngine::snippet` (spec section 12 names
/// the method; `fn snippet(` and `.snippet(` are Rust, not the SQL function of FTS5).
fn holds(line: &str, needle: &str) -> bool {
    line.match_indices(needle).any(|(at, _)| {
        let before = &line[..at];
        !(needle == "snippet(" && (before.ends_with("fn ") || before.ends_with('.')))
    })
}

#[test]
fn the_method_snippet_is_not_the_sql_function() {
    assert!(!holds("    fn snippet(&self, table: &str) -> SearchSql;", "snippet("));
    assert!(!holds("let s = engine().snippet(t, &i, &q, f, 16);", "snippet("));
    assert!(holds(r#"SELECT snippet("_t:fts", 1, char(1))"#, "snippet("));
    assert!(holds("format!(\"(SELECT snippet({fts}, {column}\")", "snippet("));
    assert!(holds(" a.snippet( and snippet(x)", "snippet("));
}

#[test]
fn the_words_of_fts5_are_in_the_engine_file_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for krate in fs::read_dir(root.join("crates")).unwrap() {
        let src = krate.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 50, "the walk read {} files only", files.len());
    let engine = root.join(ENGINE_FILE);
    let engine_text = fs::read_to_string(&engine).unwrap_or_else(|e| panic!("{ENGINE_FILE} cannot be read: {e}"));
    for needle in NEEDLES {
        assert!(engine_text.contains(needle), "{ENGINE_FILE} does not hold {needle:?}");
    }
    let engine = engine.canonicalize().unwrap();
    for file in &files {
        if file.canonicalize().unwrap() == engine {
            continue;
        }
        let text = fs::read_to_string(file).unwrap_or_else(|e| panic!("{} cannot be read: {e}", file.display()));
        for (number, line) in text.lines().enumerate() {
            for needle in NEEDLES {
                assert!(!holds(line, needle), "{}:{} holds {needle:?}: {line}", file.display(), number + 1);
            }
        }
    }
}
