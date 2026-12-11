//! A column of the report counts UTF-16 code units, as editors and source maps do: a character outside the Basic
//! Multilingual Plane (an emoji) before the place counts two. The README states it ("The React Compiler report").
use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};

#[test]
fn a_column_counts_utf16_code_units() {
    let source = "const s = '😀'; export function C({ run }) { try { run() } catch (e) { return <p>{String(e)}</p> } return null }\n";
    let outcome =
        compile(&Input { name: "app/x.tsx", source, map: false, options: Options { jsx_in_js: false, outlining: Outlining::On } });
    let Outcome::Unchanged { skipped, .. } = outcome else { panic!("{outcome:?}") };
    let at = source.find("function C").unwrap_or(0);
    let (units, chars) = (source[..at].encode_utf16().count() + 1, source[..at].chars().count() + 1);
    assert_eq!((units, chars), (24, 23));
    assert_eq!((skipped[0].line, skipped[0].column), (1, 24), "{skipped:?}");
    let use_at = source.find("String(e)").unwrap_or(0) + "String(".len();
    assert_eq!(skipped[0].diagnostics[0].column as usize, source[..use_at].encode_utf16().count() + 1, "{skipped:?}");
}
