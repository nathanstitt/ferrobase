//! React Compiler for one file: text in, text and a source map out.
//!
//! The crate holds its own Oxc version (the one that the compiler needs). Rolldown has another Oxc version:
//! the two share no type, so only text crosses this interface.
//!
//! # Known limits of the port
//!
//! The port (`oxc_react_compiler` 0.143.0) has three counters for the whole process, and none is reset:
//! - `NEXT_VALUE_ID` (`infer_mutation_aliasing_effects.rs`): `ValueId::new()` adds 1 for each allocation site.
//!   The ids of `ValueId::from_identifier` have the high bit set, so that the two kinds do not collide. After
//!   2^31 calls of `ValueId::new()` in one process, the counter reaches the high bit, and the two kinds of id
//!   can be equal: the compiler can then join two values that are different. A long-lived process (the
//!   `serve` command) can reach this count. This crate does nothing about it; a later task that compiles in
//!   `serve` must know it (for example, compile in a child process, or restart after a number of files).
//! - `REF_ID_COUNTER` (`validate_no_ref_access_in_render.rs`) is a non-max `u32` index: at 2^32 − 1 calls it
//!   panics, and [`compile`] gives [`Outcome::Failed`] for each file after that.
//! - `COUNTER` (`object_shape.rs`) names generated shapes; it wraps after 2^32 calls.
//!
//! The order in which threads take numbers from these counters does not change the output: a test compiles
//! the same files on parallel threads and compares the bytes and the diagnostics (`tests/parallel.rs`).
//!
//! A stack overflow in the port or in Oxc is not a panic: it ends the process, and [`compile`] cannot catch
//! it. The caller must run [`compile`] on a thread with a large enough stack (`tests/stack.rs` measures one).
//!
//! # Places
//!
//! A line or a column in this crate is from 1. A column counts UTF-16 code units (as editors and source maps
//! do). A line ends at LF, CRLF or CR. A byte-order mark at the start of the file is not counted.
mod candidates;
mod group;
mod guard;

use std::path::PathBuf;

use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::{Parser, ParserReturn};
use oxc_react_compiler::{CompileResult, CompilerTarget, PluginOptions};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

/// The crate that compiles, and its version. A test compares the version with Cargo.lock.
pub const COMPILER_CRATE: &str = "oxc_react_compiler";
/// The version of [`COMPILER_CRATE`].
pub const COMPILER_VERSION: &str = "0.143.0";
/// The React version that the output is for.
pub const REACT_TARGET: &str = "19";
/// The module that the output imports.
pub const RUNTIME_MODULE: &str = "react/compiler-runtime";

/// One file. `name` is the file as the app shows it (`app/index.tsx`): it gives the syntax, and it is the
/// source name of the map.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The file as the app shows it. Its extension gives the syntax.
    pub name: &'a str,
    /// The text of the file.
    pub source: &'a str,
    /// Make a source map of the output.
    pub map: bool,
}

/// A function that the compiler did not compile: a function that the compiler takes as a component or a
/// hook, with the functions inside it. Line and column give the start of the function (see "Places" in the
/// crate's documentation). An entry for diagnostics outside each such function has no name, and the place of
/// its diagnostic; both are 0 when the compiler gives no place. The field order gives the source order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Skipped {
    /// The line of the function, from 1.
    pub line: u32,
    /// The column of the function, from 1, in UTF-16 code units.
    pub column: u32,
    /// The compiler's name of the function: its own name, or the name of the variable that holds it (also
    /// through `memo(…)` or `forwardRef(…)`); `default` for a nameless `export default`.
    pub name: Option<String>,
    /// The compiler's diagnostics for the function, in source order. There is at least one.
    pub diagnostics: Vec<CompilerDiagnostic>,
}

/// A function with notes of the compiler: diagnostics that do not stop the compiler (the port's events, as
/// "useMemo() result is unused"). The fields are those of [`Skipped`].
pub type Note = Skipped;

/// One diagnostic of the compiler. Line and column are from 1 (see "Places" in the crate's documentation);
/// both are 0 when the compiler gives no place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CompilerDiagnostic {
    /// The line of the diagnostic, from 1.
    pub line: u32,
    /// The column of the diagnostic, from 1, in UTF-16 code units.
    pub column: u32,
    /// The compiler's message.
    pub reason: String,
}

/// The result of [`compile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The compiler changed the file. `map` is a source map (JSON) from `code` to `source`, when `Input::map`
    /// is set.
    Compiled {
        /// The printed output. It keeps TypeScript and JSX.
        code: String,
        /// The source map as JSON, when [`Input::map`] is set.
        map: Option<String>,
        /// The functions that the compiler did not compile.
        skipped: Vec<Skipped>,
        /// The compiler's notes, for each function: the function was compiled or skipped all the same.
        notes: Vec<Note>,
        /// The functions that a `"use no memo"` directive kept from the compiler.
        opted_out: usize,
    },
    /// The compiler changed nothing.
    Unchanged {
        /// The functions that the compiler did not compile.
        skipped: Vec<Skipped>,
        /// The compiler's notes, for each function: the function was compiled or skipped all the same.
        notes: Vec<Note>,
        /// The functions that a `"use no memo"` directive kept from the compiler.
        opted_out: usize,
    },
    /// The file cannot be compiled as a whole: a parse error, a fatal result, or a panic. The caller keeps
    /// the source.
    Failed {
        /// Why the file failed.
        reason: String,
    },
}

fn options() -> PluginOptions {
    let mut options = PluginOptions { target: CompilerTarget::Version(REACT_TARGET.to_string()), ..PluginOptions::default() };
    // As One does: the types of Reanimated's hooks, so that a shared value is not frozen.
    options.environment.enable_custom_type_definition_for_reanimated = true;
    options
}

/// The options that change the output, as one line of text: for a cache key and for an id.
#[must_use]
pub fn options_text() -> String {
    format!("mode=infer target={REACT_TARGET} reanimated-types=true")
}

/// The line and column of a byte offset of `source`, as [`CompilerDiagnostic`] states them: from 1, the column
/// in UTF-16 code units, a line ends at LF, CRLF or CR, and a BOM at the start is not counted. An offset inside
/// a character is the start of that character; an offset past the end is the end.
fn place(source: &str, offset: u32) -> (u32, u32) {
    let end = usize::try_from(offset).map_or(source.len(), |offset| source.floor_char_boundary(offset));
    let before = &source[..end];
    let (mut line, mut line_start) = (1_usize, 0);
    let bytes = source.as_bytes();
    for (at, byte) in bytes[..end].iter().enumerate() {
        let ends_line = *byte == b'\n' || (*byte == b'\r' && bytes.get(at + 1) != Some(&b'\n'));
        if ends_line {
            line += 1;
            line_start = at + 1;
        }
    }
    let text = &before[line_start..];
    let text = if line_start == 0 { text.strip_prefix('\u{feff}').unwrap_or(text) } else { text };
    let column = text.encode_utf16().count() + 1;
    (u32::try_from(line).unwrap_or(u32::MAX), u32::try_from(column).unwrap_or(u32::MAX))
}

/// The place of the first label of a diagnostic, or `(0, 0)`.
fn place_of(source: &str, diagnostic: &OxcDiagnostic) -> (u32, u32) {
    diagnostic.labels.first().map_or((0, 0), |label| place(source, label.offset()))
}

/// Compiles one file. A panic of the compiler is caught and becomes [`Outcome::Failed`].
#[must_use]
pub fn compile(input: &Input<'_>) -> Outcome {
    let (name, source, map) = (input.name, input.source, input.map);
    guard::guard(move || compile_file(name, source, map))
        .unwrap_or_else(|message| Outcome::Failed { reason: format!("the compiler stopped: {message}") })
}

/// Parses `source`, or gives the reason (with the place of the first error) why it cannot.
fn parse<'a>(allocator: &'a Allocator, name: &str, source: &'a str) -> Result<ParserReturn<'a>, String> {
    let Ok(source_type) = SourceType::from_path(name) else {
        return Err("the file name has no script extension".to_string());
    };
    let parsed = Parser::new(allocator, source, source_type).parse();
    if parsed.panicked || parsed.diagnostics.has_errors() {
        let reason = parsed.diagnostics.errors().next().map_or_else(
            || "the parser stopped".to_string(),
            |first| {
                let (line, column) = place_of(source, first);
                format!("line {line}, column {column}: {}", first.message)
            },
        );
        return Err(format!("cannot parse: {reason}"));
    }
    Ok(parsed)
}

fn compile_file(name: &str, source: &str, map: bool) -> Outcome {
    let allocator = Allocator::default();
    let mut program = match parse(&allocator, name, source) {
        Ok(parsed) => parsed.program,
        Err(reason) => return Outcome::Failed { reason },
    };
    let result = {
        let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
        oxc_react_compiler::compile(&program, &semantic, &allocator, options())
    };
    match result {
        CompileResult::Fatal { diagnostics } => {
            Outcome::Failed { reason: diagnostics.iter().next().map_or_else(|| "fatal".to_string(), |d| d.message.to_string()) }
        }
        CompileResult::Success { output: None, diagnostics } => {
            let group::Grouped { skipped, notes, opted_out } = group::group(source, &program, &diagnostics);
            Outcome::Unchanged { skipped, notes, opted_out }
        }
        CompileResult::Success { output: Some(output), diagnostics } => {
            // The functions are found in the program as the app wrote it, before the compiler's edit.
            let group::Grouped { skipped, notes, opted_out } = group::group(source, &program, &diagnostics);
            output.transform(&mut program);
            let options = CodegenOptions { source_map_path: map.then(|| PathBuf::from(name)), ..CodegenOptions::default() };
            let printed = Codegen::new().with_options(options).with_source_text(source).build(&program);
            let map = printed.map.map(|m| m.to_json_string());
            Outcome::Compiled { code: printed.code, map, skipped, notes, opted_out }
        }
    }
}

/// Parses and prints `source` with the printer of [`compile`], with no comments. For the reference test.
///
/// # Errors
///
/// The parse reason, when `source` does not parse.
pub fn reprint(name: &str, source: &str) -> Result<String, String> {
    let allocator = Allocator::default();
    let program = parse(&allocator, name, source)?.program;
    let options = CodegenOptions { comments: CommentOptions::disabled(), ..CodegenOptions::default() };
    Ok(Codegen::new().with_options(options).build(&program).code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPONENT: &str =
        "export function Hello({ name }: { name: string }) {\n    const text = `Hello ${name}`\n    return <p>{text}</p>\n}\n";

    /// A component that writes a ref during render (line 4) and reads it (line 5).
    const BAD: &str = "import { useRef } from 'react'\nexport function Bad() {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>{renders.current}</p>\n}\n";

    fn run(name: &str, source: &str) -> Outcome {
        compile(&Input { name, source, map: false })
    }

    #[test]
    fn a_component_is_compiled_and_imports_the_runtime() {
        let Outcome::Compiled { code, map, skipped, notes, opted_out } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert!(code.contains(RUNTIME_MODULE), "{code}");
        assert!(code.contains("_c("), "{code}");
        // The output keeps TypeScript and JSX: Rolldown or SWC removes them later. The compiler itself drops
        // the type annotations of a compiled function's parameters and declarations, but not an `as` cast.
        assert!(code.contains("<p>"), "{code}");
        assert_eq!((map, skipped, notes, opted_out), (None, vec![], vec![], 0));
        let typed = COMPONENT.replace("`Hello ${name}`", "`Hello ${name}` as string");
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", &typed) else { panic!("not compiled") };
        assert!(code.contains("as string"), "{code}");
    }

    #[test]
    fn a_file_with_no_component_is_unchanged() {
        assert_eq!(
            run("lib/sum.ts", "export const sum = (a: number, b: number) => a + b\n"),
            Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 0 }
        );
    }

    #[test]
    fn use_no_memo_in_a_function_or_at_the_top_of_a_file_stops_the_compiler() {
        let in_function = COMPONENT.replace("{\n    const text", "{\n    'use no memo'\n    const text");
        assert_eq!(run("app/hello.tsx", &in_function), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 });
        let in_file = format!("'use no memo'\n{COMPONENT}");
        assert_eq!(run("app/hello.tsx", &in_file), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 });
    }

    #[test]
    fn an_opted_out_function_that_breaks_a_rule_is_not_skipped() {
        // The compiler still reports the problems of an opted-out function; the crate drops them.
        let in_function = BAD.replace("{\n    const renders", "{\n    'use no forget'\n    const renders") + COMPONENT;
        let Outcome::Compiled { code, skipped, opted_out, .. } = run("app/two.tsx", &in_function) else { panic!("not compiled") };
        assert_eq!((skipped, opted_out), (vec![], 1));
        assert!(code.contains("renders.current += 1") && code.contains("_c("), "{code}");
        let in_file = format!("'use no memo'\n{BAD}{COMPONENT}");
        assert_eq!(run("app/two.tsx", &in_file), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 2 });
    }

    #[test]
    fn a_file_directive_counts_only_the_functions_that_the_compiler_would_compile() {
        // An object of arrows and a function that returns no React node are not compile candidates.
        let source = "'use no memo'\nexport const Screens = { Home: () => <p/>, About: () => <i/> }\nexport function Point() { return { x: 1 } }\nexport default function () { return <p/> }\n";
        assert_eq!(run("app/x.tsx", source), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 0 });
        let with_memo = "'use no memo'\nimport { memo } from 'react'\nexport default memo(() => <p/>)\n";
        assert_eq!(run("app/x.tsx", with_memo), Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 });
    }

    #[test]
    fn a_nameless_default_export_is_named_default() {
        let source = "import { memo, useRef } from 'react'\nexport default memo(() => {\n    const r = useRef(0)\n    r.current = 1\n    return <p/>\n})\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", source) else { panic!("changed") };
        assert_eq!(skipped.iter().map(|s| (s.name.as_deref(), s.line)).collect::<Vec<_>>(), [(Some("default"), 2)], "{skipped:?}");
    }

    #[test]
    fn a_component_made_inside_a_factory_is_its_own_entry() {
        let source = "import { useRef } from 'react'\nexport function make() {\n    const Inner = () => {\n        const r = useRef(0)\n        r.current = 1\n        return <p/>\n    }\n    return Inner\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", source) else { panic!("changed") };
        assert_eq!(
            skipped.iter().map(|s| (s.name.as_deref(), s.line, s.column)).collect::<Vec<_>>(),
            [(Some("Inner"), 3, 19)],
            "{skipped:?}"
        );
    }

    #[test]
    fn a_compiled_function_with_a_note_is_not_skipped() {
        // The port logs `VoidUseMemo` as an event and compiles the function.
        let source = "import { useMemo } from 'react'\nexport function A({ x }) {\n    useMemo(() => f(x), [x])\n    return <p/>\n}\n";
        let Outcome::Compiled { code, skipped, notes, .. } = run("app/a.tsx", source) else { panic!("not compiled") };
        assert!(code.contains("_c("), "{code}");
        assert_eq!(skipped, vec![]);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!((notes[0].name.as_deref(), notes[0].line, places(&notes[0])), (Some("A"), 2, vec![(3, 5)]), "{notes:?}");
        assert!(notes[0].diagnostics[0].reason.contains("VoidUseMemo"), "{notes:?}");
    }

    #[test]
    fn an_eslint_suppression_does_not_stop_the_compiler() {
        // With the compiler's own checks on (the default, as in the Babel plugin), ESLint comments are not read.
        let file_wide =
            format!("/* eslint-disable react-hooks/exhaustive-deps */\n{COMPONENT}export function B() {{\n    return <i/>\n}}\n");
        let Outcome::Compiled { code, skipped, .. } = run("app/x.tsx", &file_wide) else { panic!("not compiled") };
        assert_eq!((code.matches("_c(").count(), skipped), (2, vec![]));
        let next_line = format!("// eslint-disable-next-line react-hooks/rules-of-hooks\n{COMPONENT}");
        assert!(matches!(run("app/x.tsx", &next_line), Outcome::Compiled { skipped, .. } if skipped.is_empty()));
    }

    #[test]
    fn a_flow_suppression_inside_a_function_skips_that_function_by_name() {
        let inside = "export function A({ x }) {\n    // $FlowFixMe[react-rule-hook]\n    return <p>{x}</p>\n}\nexport function B() {\n    return <i/>\n}\n";
        let Outcome::Compiled { skipped, .. } = run("app/x.tsx", inside) else { panic!("not compiled") };
        assert_eq!(skipped.iter().map(|s| (s.name.as_deref(), places(s))).collect::<Vec<_>>(), [(Some("A"), vec![(2, 5)])]);
        assert!(skipped[0].diagnostics[0].reason.contains("Suppression"), "{skipped:?}");
        // Before the function, or a TypeScript comment: no effect.
        for comment in ["// $FlowFixMe[react-rule-hook]\n", "// @ts-ignore\n", "/* @ts-expect-error */\n"] {
            let source = format!("{comment}{COMPONENT}");
            assert!(matches!(run("app/x.tsx", &source), Outcome::Compiled { skipped, .. } if skipped.is_empty()), "{comment}");
        }
    }

    #[test]
    fn a_place_after_non_ascii_text_counts_utf16_units() {
        // `é` is 1 UTF-16 unit (2 bytes), and the emoji is 2 units (4 bytes). The ref read is after both.
        let source = "import { useRef } from 'react'\nexport function Bad() {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>é😀{renders.current}</p>\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", source) else { panic!("changed") };
        assert_eq!(places(&skipped[0]), [(4, 5), (5, 19)], "{skipped:?}");
    }

    #[test]
    fn a_bom_is_not_counted_and_crlf_is_one_line_end() {
        // The function starts on line 1, after the BOM; the import is at the end (an import is hoisted).
        let with_bom = "\u{feff}export function Bad() {\n    const renders = useRef(0)\nrenders.current += 1\n    return <p>{renders.current}</p>\n}\nimport { useRef } from 'react'\n";
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", with_bom) else { panic!("changed") };
        assert_eq!((skipped[0].line, skipped[0].column), (1, 8), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(3, 1), (4, 16)], "{skipped:?}");
        let crlf = BAD.replace('\n', "\r\n");
        let Outcome::Unchanged { skipped, .. } = run("app/x.tsx", &crlf) else { panic!("changed") };
        assert_eq!(places(&skipped[0]), [(4, 5), (5, 16)], "{skipped:?}");
    }

    #[test]
    fn place_counts_utf16_from_one_and_rounds_down_inside_a_character() {
        let source = "\u{feff}a😀b\r\ncé\rd";
        // The BOM is at offset 0..3; `a` 3; the emoji 4..8; `b` 8; CR LF 9..11; `c` 11; `é` 12..14; CR 14; `d` 15.
        assert_eq!(place(source, 3), (1, 1));
        assert_eq!(place(source, 8), (1, 4));
        assert_eq!(place(source, 6), (1, 2), "inside the emoji: its start");
        assert_eq!(place(source, 11), (2, 1));
        assert_eq!(place(source, 13), (2, 2), "inside `é`: its start");
        assert_eq!(place(source, 15), (3, 1));
        assert_eq!(place(source, 99), (3, 2), "past the end: the end");
    }

    #[test]
    fn a_compiled_file_is_unchanged() {
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert!(matches!(run("app/hello.tsx", &code), Outcome::Unchanged { .. }));
    }

    #[test]
    fn an_app_name_c_does_not_collide() {
        let source = format!("const _c = 1\nexport const one = _c\n{COMPONENT}");
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", &source) else { panic!("not compiled") };
        assert!(code.contains("const _c = 1"), "{code}");
        // The printed code parses again: no name is declared two times.
        reprint("app/hello.tsx", &code).unwrap();
    }

    fn places(skipped: &Skipped) -> Vec<(u32, u32)> {
        skipped.diagnostics.iter().map(|d| (d.line, d.column)).collect()
    }

    #[test]
    fn a_broken_rule_leaves_the_function_and_names_its_place() {
        // The first component writes a ref during render, and reads it; the second is correct.
        let source = BAD.to_string() + COMPONENT;
        let Outcome::Compiled { code, skipped, .. } = run("app/two.tsx", &source) else { panic!("not compiled") };
        assert_eq!(code.matches("_c(").count(), 1, "only Hello has a cache: {code}");
        assert!(code.contains("renders.current += 1"), "Bad stays as written: {code}");
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!((skipped[0].name.as_deref(), skipped[0].line), (Some("Bad"), 2), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(4, 5), (5, 16)], "{skipped:?}");
        assert!(skipped[0].diagnostics.iter().all(|d| d.reason.contains("Refs")), "{skipped:?}");
    }

    #[test]
    fn two_broken_functions_are_two_entries() {
        let source = format!("{BAD}{}", BAD.replace("import { useRef } from 'react'\n", "").replace("Bad", "Worse"));
        let Outcome::Unchanged { skipped, .. } = run("app/two.tsx", &source) else { panic!("changed") };
        let names: Vec<_> = skipped.iter().map(|s| (s.name.as_deref(), s.line, s.diagnostics.len())).collect();
        assert_eq!(names, [(Some("Bad"), 2, 2), (Some("Worse"), 7, 2)], "{skipped:?}");
    }

    #[test]
    fn a_broken_function_inside_a_component_is_one_entry_for_the_component() {
        // The diagnostic is inside the inner function `bump` (line 4), and the entry is for `Outer`.
        let source = "let count = 0\nexport function Outer() {\n    const bump = () => {\n        count += 1\n    }\n    bump()\n    return <p>{count}</p>\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/outer.tsx", source) else { panic!("changed") };
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!((skipped[0].name.as_deref(), skipped[0].line, skipped[0].column), (Some("Outer"), 2, 8), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(4, 9)], "{skipped:?}");
    }

    #[test]
    fn an_arrow_component_has_the_name_of_its_constant() {
        let source = "import { useRef } from 'react'\nexport const Bad = () => {\n    const renders = useRef(0)\n    renders.current += 1\n    return <p>{renders.current}</p>\n}\n";
        let Outcome::Unchanged { skipped, .. } = run("app/arrow.tsx", source) else { panic!("changed") };
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!((skipped[0].name.as_deref(), skipped[0].line), (Some("Bad"), 2), "{skipped:?}");
        assert_eq!(places(&skipped[0]), [(4, 5), (5, 16)], "{skipped:?}");
    }

    #[test]
    fn a_parse_error_is_a_failure_with_the_line() {
        let Outcome::Failed { reason } = run("app/x.tsx", "export const = 1\n") else { panic!("not failed") };
        assert!(reason.starts_with("cannot parse: line 1, column "), "{reason}");
    }

    #[test]
    fn the_map_names_the_file_and_holds_no_absolute_path() {
        let Outcome::Compiled { map: Some(map), .. } = compile(&Input { name: "app/hello.tsx", source: COMPONENT, map: true }) else {
            panic!("no map")
        };
        assert!(map.contains("\"app/hello.tsx\""), "{map}");
        assert!(!map.contains("/Users/") && !map.contains("/home/"), "{map}");
    }

    #[test]
    fn two_runs_give_equal_bytes() {
        let input = Input { name: "app/hello.tsx", source: COMPONENT, map: true };
        assert_eq!(compile(&input), compile(&input));
    }

    #[test]
    fn the_version_is_the_version_of_cargo_lock() {
        let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
        let entry = format!("name = \"{COMPILER_CRATE}\"\nversion = \"{COMPILER_VERSION}\"");
        assert!(lock.contains(&entry), "Cargo.lock has another version of {COMPILER_CRATE}: change COMPILER_VERSION");
    }

    #[test]
    fn the_release_profile_does_not_abort_on_a_panic() {
        let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml")).unwrap();
        // The manifest's comment names the setting, so only the text before a `#` counts.
        let settings = manifest.lines().map(|line| line.split('#').next().unwrap_or_default().replace(' ', ""));
        assert!(!settings.into_iter().any(|line| line == "panic=\"abort\""), "with panic = abort the guard catches nothing");
    }
}
