//! React Compiler for one file: text in, text and a source map out.
//!
//! The crate holds its own Oxc version (the one that the compiler needs). Rolldown has another Oxc version:
//! the two share no type, so only text crosses this interface.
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

/// A function that the compiler did not compile: a function at module level (a component or a hook), with
/// the functions inside it. Line and column are from 1 and give the start of the function. An entry for
/// diagnostics outside each function has no name, and the place of its diagnostic; both are 0 when the
/// compiler gives no place. The field order gives the source order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Skipped {
    /// The line of the function, from 1.
    pub line: u32,
    /// The column of the function in characters, from 1.
    pub column: u32,
    /// The function's name: its own name, or the name of the constant that holds it.
    pub name: Option<String>,
    /// The compiler's diagnostics for the function, in source order. There is at least one.
    pub diagnostics: Vec<CompilerDiagnostic>,
}

/// One diagnostic of the compiler. Line and column are from 1; both are 0 when the compiler gives no place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CompilerDiagnostic {
    /// The line of the diagnostic, from 1.
    pub line: u32,
    /// The column of the diagnostic in characters, from 1.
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
        /// The functions that a `"use no memo"` directive kept from the compiler.
        opted_out: usize,
    },
    /// The compiler changed nothing.
    Unchanged {
        /// The functions that the compiler did not compile.
        skipped: Vec<Skipped>,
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

/// The line and column (from 1) of a byte offset of `source`.
fn place(source: &str, offset: u32) -> (u32, u32) {
    let end = usize::try_from(offset).map_or(source.len(), |offset| offset.min(source.len()));
    let before = source.get(..end).unwrap_or(source);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |last| last.chars().count()) + 1;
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
            let (skipped, opted_out) = group::group(source, &program, &diagnostics);
            Outcome::Unchanged { skipped, opted_out }
        }
        CompileResult::Success { output: Some(output), diagnostics } => {
            // The functions are found in the program as the app wrote it, before the compiler's edit.
            let (skipped, opted_out) = group::group(source, &program, &diagnostics);
            output.transform(&mut program);
            let options = CodegenOptions { source_map_path: map.then(|| PathBuf::from(name)), ..CodegenOptions::default() };
            let printed = Codegen::new().with_options(options).with_source_text(source).build(&program);
            Outcome::Compiled { code: printed.code, map: printed.map.map(|m| m.to_json_string()), skipped, opted_out }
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
        let Outcome::Compiled { code, map, skipped, opted_out } = run("app/hello.tsx", COMPONENT) else { panic!("not compiled") };
        assert!(code.contains(RUNTIME_MODULE), "{code}");
        assert!(code.contains("_c("), "{code}");
        // The output keeps TypeScript and JSX: Rolldown or SWC removes them later. The compiler itself drops
        // the type annotations of a compiled function's parameters and declarations, but not an `as` cast.
        assert!(code.contains("<p>"), "{code}");
        assert_eq!((map, skipped, opted_out), (None, vec![], 0));
        let typed = COMPONENT.replace("`Hello ${name}`", "`Hello ${name}` as string");
        let Outcome::Compiled { code, .. } = run("app/hello.tsx", &typed) else { panic!("not compiled") };
        assert!(code.contains("as string"), "{code}");
    }

    #[test]
    fn a_file_with_no_component_is_unchanged() {
        assert_eq!(
            run("lib/sum.ts", "export const sum = (a: number, b: number) => a + b\n"),
            Outcome::Unchanged { skipped: vec![], opted_out: 0 }
        );
    }

    #[test]
    fn use_no_memo_in_a_function_or_at_the_top_of_a_file_stops_the_compiler() {
        let in_function = COMPONENT.replace("{\n    const text", "{\n    'use no memo'\n    const text");
        assert_eq!(run("app/hello.tsx", &in_function), Outcome::Unchanged { skipped: vec![], opted_out: 1 });
        let in_file = format!("'use no memo'\n{COMPONENT}");
        assert_eq!(run("app/hello.tsx", &in_file), Outcome::Unchanged { skipped: vec![], opted_out: 1 });
    }

    #[test]
    fn an_opted_out_function_that_breaks_a_rule_is_not_skipped() {
        // The compiler still reports the problems of an opted-out function; the crate drops them.
        let in_function = BAD.replace("{\n    const renders", "{\n    'use no forget'\n    const renders") + COMPONENT;
        let Outcome::Compiled { code, skipped, opted_out, .. } = run("app/two.tsx", &in_function) else { panic!("not compiled") };
        assert_eq!((skipped, opted_out), (vec![], 1));
        assert!(code.contains("renders.current += 1") && code.contains("_c("), "{code}");
        let in_file = format!("'use no memo'\n{BAD}{COMPONENT}");
        assert_eq!(run("app/two.tsx", &in_file), Outcome::Unchanged { skipped: vec![], opted_out: 2 });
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
