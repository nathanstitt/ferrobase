//! A function whose `catch` parameter is read or written in a nested function is not compiled.
//!
//! The port compiles such a function wrongly: when the catch body assigns the parameter, the output assigns a name
//! that it does not declare (`catch (t1) { error = … }`), which is a `ReferenceError` at run time. The Babel plugin
//! does not compile any such function (its invariant "Expected all references to a variable to be consistently
//! local or context references"). The crate does the same, and reports the function as skipped with the category
//! `Invariant` at the first reference in a nested function, where the plugin reports it.
use std::collections::BTreeSet;

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, Skipped, compile};
use oxc_allocator::Allocator;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;

const OPTIONS: Options = Options { jsx_in_js: false, outlining: Outlining::On };

fn run(source: &str) -> Outcome {
    compile(&Input { name: "app/x.tsx", source, map: false, options: OPTIONS })
}

/// The names that `code` reads or writes and that no scope of it declares.
fn unresolved(code: &str) -> BTreeSet<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::tsx()).parse();
    assert!(parsed.diagnostics.is_empty(), "{:?}\n{code}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
    semantic.scoping().root_unresolved_references().keys().map(ToString::to_string).collect()
}

/// The skipped functions of `outcome`, as `(name, line, column, reason)` of their first diagnostic.
fn skipped(outcome: &Outcome) -> Vec<(String, u32, u32, String)> {
    let list: &[Skipped] = match outcome {
        Outcome::Compiled { skipped, .. } | Outcome::Unchanged { skipped, .. } => skipped,
        other => panic!("{other:?}"),
    };
    list.iter()
        .map(|s| {
            let first = &s.diagnostics[0];
            (s.name.clone().unwrap_or_default(), first.line, first.column, first.reason.clone())
        })
        .collect()
}

/// `outcome` declines the function `name` for its catch parameter `parameter` at `line` and `column`, and its output
/// (if any) reads no name that the source does not.
fn assert_declined(source: &str, outcome: &Outcome, name: &str, parameter: &str, line: u32, column: u32) {
    let found = skipped(outcome);
    let reason = format!(
        "[ReactCompiler] Invariant: the catch parameter `{parameter}` is used in a nested function; such a function is not compiled"
    );
    assert!(found.contains(&(name.to_string(), line, column, reason)), "{found:?}");
    if let Outcome::Compiled { code, .. } = outcome {
        let added: Vec<_> = unresolved(code).difference(&unresolved(source)).cloned().collect();
        assert!(added.is_empty(), "the output reads {added:?}, which it does not declare:\n{code}");
        assert!(!code.contains("use no memo") || source.contains("use no memo"), "{code}");
    }
}

fn compiled(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Compiled { code, .. } => code,
        other => panic!("not compiled: {other:?}"),
    }
}

const REASSIGN: &str = "import { useState } from 'react'
export function useWrap(send: () => void) {
    const [, setKept] = useState<() => unknown>()
    const run = () => {
        try {
            send()
        } catch (error) {
            error = 'wrapped:' + String(error)
            setKept(() => () => error)
        }
    }
    return run
}
";

#[test]
fn a_catch_parameter_that_the_catch_reassigns_and_a_closure_reads_is_not_compiled() {
    let outcome = run(REASSIGN);
    assert!(matches!(outcome, Outcome::Unchanged { .. }), "{outcome:?}");
    assert_declined(REASSIGN, &outcome, "useWrap", "error", 9, 33);
}

#[test]
fn a_catch_parameter_that_a_closure_assigns_is_not_compiled() {
    let source = "import { useState } from 'react'
export function useWrap(send: () => void) {
    const [, setKept] = useState<() => unknown>()
    const run = () => {
        try {
            send()
        } catch (error) {
            setKept(() => () => {
                error = 'later'
                return error
            })
        }
    }
    return run
}
";
    let outcome = run(source);
    assert!(matches!(outcome, Outcome::Unchanged { .. }), "{outcome:?}");
    assert_declined(source, &outcome, "useWrap", "error", 9, 17);
}

#[test]
fn each_binding_of_a_destructured_catch_parameter_counts() {
    let source = "import { useState } from 'react'
export function Report() {
    const [kept, setKept] = useState<() => unknown>()
    const run = () => {
        try {
            JSON.parse('x')
        } catch ({ name, message }) {
            setKept(() => () => message)
        }
    }
    return <p onClick={run}>{String(kept)}</p>
}
";
    let outcome = run(source);
    assert!(matches!(outcome, Outcome::Unchanged { .. }), "{outcome:?}");
    assert_declined(source, &outcome, "Report", "message", 8, 33);
}

/// The try is in a function that is not itself compiled as a unit: the compiler compiles it as a part of the
/// component around it, so the component is the function that is not compiled.
#[test]
fn a_catch_in_a_nested_function_declines_the_compiled_function_around_it() {
    let source = "export function Panel({ load }: { load: () => void }) {
    function attempt() {
        try {
            load()
        } catch (failure) {
            return () => String(failure)
        }
        return () => 'ok'
    }
    return <p>{attempt()()}</p>
}
";
    let outcome = run(source);
    assert!(matches!(outcome, Outcome::Unchanged { .. }), "{outcome:?}");
    assert_declined(source, &outcome, "Panel", "failure", 6, 33);
}

/// `outcome` declines the function `name` because its own body reads the catch parameter `parameter`, at `line` and
/// `column`.
fn assert_declined_in_body(outcome: &Outcome, name: &str, parameter: &str, line: u32, column: u32) {
    let reason = format!(
        "[ReactCompiler] Invariant: the catch parameter `{parameter}` is used in the function's own body, where the compiler does not track it; such a function is not compiled"
    );
    let found = skipped(outcome);
    assert!(found.contains(&(name.to_string(), line, column, reason)), "{found:?}");
}

/// A catch parameter that the function's own body reads (not a nested function). The compiler does not take the
/// parameter as a value that changes between renders: a memo block in the catch body that reads it is tested on
/// the sentinel only, so a later render with another error shows the first error (the port and the plugin give the
/// same wrong output). Such a function is not compiled, also when the parameter is reassigned or destructured.
#[test]
fn a_catch_parameter_that_the_own_body_reads_declines_the_function() {
    let cases = [
        ("export function C({ run }) { try { run() } catch (e) { return <p>{String(e)}</p> } return null }\n", "e", 74),
        ("export function C({ run }) { try { run() } catch (e) { e = String(e) + '!'; return <p>{e}</p> } return null }\n", "e", 56),
        ("export function C({ run }) { try { run() } catch (e) { e += '!'; return <p>{e}</p> } return null }\n", "e", 56),
        (
            "export function C({ run }) { try { run() } catch ({ message }) { message = message + '!'; return <p>{message}</p> } return null }\n",
            "message",
            66,
        ),
    ];
    for (source, parameter, column) in cases {
        let outcome = run(source);
        assert!(matches!(outcome, Outcome::Unchanged { .. }), "{source}: {outcome:?}");
        assert_declined_in_body(&outcome, "C", parameter, 1, column);
    }
    // A value that the catch body derives from the parameter and that the compiled output would read outside any
    // memo block is right in both compilers; the rule declines the function all the same (its cost).
    let derived = "export function Parsed({ text }: { text: string }) {
    let shown
    try {
        shown = JSON.parse(text).name
    } catch (error) {
        shown = String(error)
    }
    return <p>{shown}</p>
}
";
    assert_declined_in_body(&run(derived), "Parsed", "error", 6, 24);
}

/// A catch clause whose parameter the function does not read, a catch with no parameter, and a catch in a callback
/// that reads its parameter there (no memo block is in a callback): compiled.
#[test]
fn a_catch_parameter_that_no_render_code_reads_is_compiled() {
    for source in [
        "export function C({ run }) { try { run() } catch (e) { return <p>failed</p> } return null }\n",
        "export function C({ run }) { try { run() } catch { return <p>failed</p> } return null }\n",
        "export function C({ run, report }) {\n    const onClick = () => { try { run() } catch (e) { report(e) } }\n    return <p onClick={onClick}>x</p>\n}\n",
    ] {
        let outcome = run(source);
        let code = compiled(&outcome);
        assert!(skipped(&outcome).is_empty(), "{source}: {outcome:?}");
        // `Symbol` is the memo cache's sentinel, a global of the language.
        let added: Vec<_> = unresolved(code).difference(&unresolved(source)).filter(|n| *n != "Symbol").cloned().collect();
        assert!(added.is_empty(), "{added:?}\n{code}");
    }
}

/// The way out that the README gives: a copy of the parameter in a `const`, which the closure reads. Compiled, with
/// no name that the output does not declare.
#[test]
fn a_copy_of_the_catch_parameter_in_a_closure_is_compiled() {
    let source = REASSIGN.replace(
        "error = 'wrapped:' + String(error)\n            setKept(() => () => error)",
        "const wrapped = 'wrapped:' + String(error)\n            setKept(() => () => wrapped)",
    );
    assert_ne!(source, REASSIGN);
    let outcome = run(&source);
    let code = compiled(&outcome);
    assert!(skipped(&outcome).is_empty(), "{outcome:?}");
    assert!(unresolved(code).is_subset(&unresolved(&source)), "{code}");
}

/// In a file with one such function and one other component, the other component is compiled.
#[test]
fn the_other_functions_of_the_file_are_compiled() {
    let source = format!(
        "{REASSIGN}export function Hello({{ name }}: {{ name: string }}) {{\n    const text = `Hello ${{name}}`\n    return <p>{{text}}</p>\n}}\n"
    );
    let outcome = run(&source);
    let code = compiled(&outcome);
    assert_declined(&source, &outcome, "useWrap", "error", 9, 33);
    assert_eq!(skipped(&outcome).len(), 1, "{outcome:?}");
    assert!(code.contains("_c("), "{code}");
    // The declined function is in the output as the app wrote it.
    assert!(code.contains("error = \"wrapped:\" + String(error)"), "{code}");
    assert!(code.contains("catch (error)"), "{code}");
}

/// A compiled arrow with an expression body: the crate gives it a block body for the compile and makes it an
/// expression body again, so the output is the arrow as the app wrote it.
#[test]
fn an_arrow_with_an_expression_body_is_declined_and_keeps_its_form() {
    let source = "import { memo } from 'react'
export const Retry = memo(({ go }: { go: () => void }) => <button onClick={() => {
    try {
        go()
    } catch (problem) {
        setTimeout(() => console.log(problem))
    }
}}>retry</button>)
export function Hello({ name }: { name: string }) {
    const text = `Hello ${name}`
    return <p>{text}</p>
}
";
    let outcome = run(source);
    let code = compiled(&outcome);
    assert_declined(source, &outcome, "Retry", "problem", 6, 38);
    assert!(code.contains("memo(({ go }: {\n\tgo: () => void;\n}) => <button"), "{code}");
    assert!(code.contains("export function Hello(t0)"), "{code}");
}
