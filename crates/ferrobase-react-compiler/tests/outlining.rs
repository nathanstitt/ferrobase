//! Function outlining ([`Outlining`]) on the corpus of the reference test: with it off, no file has an outlined
//! `_temp`, and the files that change are only the files with one. The test prints what the option costs (the
//! files that change and the memo cache slots that they add).
use std::path::Path;

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile, options_text};

fn compiled(name: &str, source: &str, outlining: Outlining) -> String {
    match compile(&Input { name, source, map: false, options: Options { jsx_in_js: true, outlining } }) {
        Outcome::Compiled { code, .. } => code,
        _ => source.to_string(),
    }
}

/// The sum of `n` over the memo caches `_c(n)` of `code`.
fn slots(code: &str) -> usize {
    code.match_indices("_c(").filter_map(|(at, _)| code[at + 3..].split(')').next()?.parse::<usize>().ok()).sum()
}

#[test]
fn with_outlining_off_no_function_moves_to_a_temp() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let (mut outlined, mut changed, mut slots_on, mut slots_off) = (0, 0, 0, 0);
    for path in &files {
        let name = format!("app/{}", path.file_name().unwrap().to_string_lossy());
        let source = std::fs::read_to_string(path).unwrap();
        let on = compiled(&name, &source, Outlining::On);
        let off = compiled(&name, &source, Outlining::Off);
        assert!(!off.contains("function _temp"), "{name}: {off}");
        let has_temp = on.contains("function _temp");
        assert!(has_temp || on == off, "{name}: the option changed a file with no outlined function");
        outlined += usize::from(has_temp);
        changed += usize::from(on != off);
        slots_on += slots(&on);
        slots_off += slots(&off);
    }
    assert!(outlined > 0, "the corpus has no outlined function: the test proves nothing");
    println!(
        "outlining: {} files; {outlined} with an outlined function, {changed} changed by the option off; memo cache slots {slots_on} on, {slots_off} off",
        files.len()
    );
}

#[test]
fn the_options_text_names_the_outlining() {
    let text = |outlining| options_text(Options { jsx_in_js: true, outlining });
    assert!(text(Outlining::On).ends_with(" outlining=on"));
    assert!(text(Outlining::Off).ends_with(" outlining=off"));
}
