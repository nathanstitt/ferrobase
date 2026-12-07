//! A compile candidate (a component or a hook) in which a `catch` parameter is used, at any depth, is not compiled.
//!
//! The compiler gives wrong output for such a function in two ways. When a nested function uses the parameter and
//! the catch body assigns it, the port's output assigns a name that it does not declare (a `ReferenceError` at run
//! time). And the compiler (the port and the Babel plugin) does not take a catch parameter as a value that changes
//! between renders: a memo block in the catch body that reads it is tested on the sentinel only, so a later render
//! with another error shows the first one. The compiler inlines a `useMemo` callback and an IIFE into the component,
//! so this also holds there. The crate reports such a function as skipped (`Invariant`) at the first use of the
//! parameter. A function declared at module level is not a part of a component, so a `try`/`catch` there keeps the
//! component compiled.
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

/// The names that `code` reads or writes and that no scope of it declares, but the globals that the compiler
/// writes (`Symbol` of the memo cache's sentinel).
fn unresolved(code: &str) -> BTreeSet<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::tsx()).parse();
    assert!(parsed.diagnostics.is_empty(), "{:?}\n{code}", parsed.diagnostics);
    let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
    semantic.scoping().root_unresolved_references().keys().map(ToString::to_string).filter(|n| n != "Symbol").collect()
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

/// The line and the column (from 1) of the first use of `parameter` after the catch clause that binds it (the first
/// `catch (` whose parameter text holds the name). The sources here are ASCII, so a column is a byte count.
fn first_use(source: &str, parameter: &str) -> (u32, u32) {
    let word = |at: usize| {
        let before = source[..at].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        let after = source[at + parameter.len()..].chars().next().is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        before && after
    };
    let clause = source.match_indices("catch (").map(|(at, _)| at).find(|at| {
        let close = source[*at..].find(')').map_or(0, |end| at + end);
        source[*at..close].contains(parameter)
    });
    let Some(clause) = clause else { panic!("no catch clause binds {parameter}") };
    let body = clause + source[clause..].find(") {").unwrap_or(0) + 3;
    let Some(at) = source[body..].match_indices(parameter).map(|(i, _)| body + i).find(|at| word(*at)) else {
        panic!("{parameter} is not used")
    };
    let line = source[..at].matches('\n').count() + 1;
    let column = at - source[..at].rfind('\n').map_or(0, |n| n + 1) + 1;
    (u32::try_from(line).unwrap_or(0), u32::try_from(column).unwrap_or(0))
}

/// `outcome` declines the function `name` for its catch parameter `parameter`, at the parameter's first use; its
/// output (if any) uses no name that the source does not declare, and has no directive of the crate.
fn assert_declined(source: &str, outcome: &Outcome, name: &str, parameter: &str) {
    let (line, column) = first_use(source, parameter);
    let reason = format!(
        "[ReactCompiler] Invariant: a catch parameter (`{parameter}`) is used in this function; the compiler can give a stale value for it, so the function is not compiled"
    );
    let found = skipped(outcome);
    assert!(found.contains(&(name.to_string(), line, column, reason)), "{found:?}");
    if let Outcome::Compiled { code, .. } = outcome {
        let added: Vec<_> = unresolved(code).difference(&unresolved(source)).cloned().collect();
        assert!(added.is_empty(), "the output uses {added:?}, which it does not declare:\n{code}");
        assert!(!code.contains("use no memo") || source.contains("use no memo"), "{code}");
    }
}

/// `source` is declined as a whole: one function, `name`, and the output is the source.
fn assert_only_declined(source: &str, name: &str, parameter: &str) {
    let outcome = run(source);
    assert!(matches!(outcome, Outcome::Unchanged { .. }), "{source}\n{outcome:?}");
    assert_declined(source, &outcome, name, parameter);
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

/// A closure uses the parameter: the port's output would assign an undeclared name when the catch body (or the
/// closure) assigns it.
#[test]
fn a_catch_parameter_in_a_closure_declines_the_function() {
    assert_only_declined(REASSIGN, "useWrap", "error");
    let closure_assigns = "import { useState } from 'react'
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
    assert_only_declined(closure_assigns, "useWrap", "error");
    let destructured = "import { useState } from 'react'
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
    assert_only_declined(destructured, "Report", "message");
}

/// The component's own body reads the parameter: a memo block in the catch body would be tested on the sentinel
/// only (the port and the plugin give the same output). Also when the parameter is reassigned or destructured, and
/// when the value only reaches the element through another variable (the rule's cost: that output is right).
#[test]
fn a_catch_parameter_in_the_own_body_declines_the_function() {
    for (source, parameter) in [
        ("export function C({ run }) { try { run() } catch (e) { return <p>{String(e)}</p> } return null }\n", "e"),
        ("export function C({ run }) { try { run() } catch (e) { e = String(e) + '!'; return <p>{e}</p> } return null }\n", "e"),
        ("export function C({ run }) { try { run() } catch (e) { e += '!'; return <p>{e}</p> } return null }\n", "e"),
        (
            "export function C({ run }) { try { run() } catch ({ message }) { message = message + '!'; return <p>{message}</p> } return null }\n",
            "message",
        ),
        (
            "export function C({ text }: { text: string }) {\n    let shown\n    try {\n        shown = JSON.parse(text).name\n    } catch (error) {\n        shown = String(error)\n    }\n    return <p>{shown}</p>\n}\n",
            "error",
        ),
    ] {
        assert_only_declined(source, "C", parameter);
    }
}

/// The compiler inlines a `useMemo` callback and an IIFE into the component: a catch there is a catch of the
/// component (the port and the plugin memoise its result on the sentinel only).
#[test]
fn a_catch_in_a_use_memo_callback_or_an_iife_declines_the_function() {
    let object_result = "import { useMemo } from 'react'
export function useParsed(text: string) {
    return useMemo(() => {
        try {
            return { ok: true, value: JSON.parse(text) }
        } catch (e) {
            return { ok: false, error: (e as Error).message }
        }
    }, [text])
}
";
    assert_only_declined(object_result, "useParsed", "e");
    let jsx_result = "import { useMemo } from 'react'
export function A({ text }: { text: string }) {
    const view = useMemo(() => {
        try {
            return <p>{JSON.parse(text).a}</p>
        } catch (e) {
            return <p>{(e as Error).message}</p>
        }
    }, [text])
    return <div>{view}</div>
}
";
    assert_only_declined(jsx_result, "A", "e");
    let iife = "export function A({ text }: { text: string }) {
    const view = (() => {
        try {
            return JSON.parse(text).a
        } catch (e) {
            const m = <b>{(e as Error).message}</b>
            return m
        }
    })()
    return <div>{view}</div>
}
";
    assert_only_declined(iife, "A", "e");
}

/// A callback that runs later (`useCallback`, an event handler) holds no memo block, so its catch gives no stale
/// value; the rule declines the function all the same (its cost: one rule, with no case that a later compiler can
/// turn into a stale value).
#[test]
fn a_catch_in_a_callback_declines_the_function_as_a_cost() {
    let use_callback = "import { useCallback } from 'react'
export function useSend(send: () => void, report: (e: unknown) => void) {
    return useCallback(() => {
        try {
            send()
        } catch (e) {
            report(e)
        }
    }, [send, report])
}
";
    assert_only_declined(use_callback, "useSend", "e");
    let handler = "export function C({ run, report }: { run: () => void; report: (e: unknown) => void }) {
    const onClick = () => {
        try {
            run()
        } catch (e) {
            report(e)
        }
    }
    return <p onClick={onClick}>x</p>
}
";
    assert_only_declined(handler, "C", "e");
}

/// A function declared inside the component (not a candidate of its own) and an inner component: each is a part of
/// the outer candidate, which is not compiled.
#[test]
fn a_catch_in_a_function_declared_inside_the_component_declines_the_component() {
    let helper = "export function Panel({ load }: { load: () => string }) {
    function attempt() {
        try {
            return load()
        } catch (failure) {
            return String(failure)
        }
    }
    return <p>{attempt()}</p>
}
";
    assert_only_declined(helper, "Panel", "failure");
    let closure = "export function Panel({ load }: { load: () => void }) {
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
    assert_only_declined(closure, "Panel", "failure");
    let inner = "export function Outer({ text }: { text: string }) {
    function Inner({ value }: { value: string }) {
        try {
            return <b>{JSON.parse(value).a}</b>
        } catch (e) {
            return <b>{String(e)}</b>
        }
    }
    return <div><Inner value={text} /></div>
}
";
    assert_only_declined(inner, "Outer", "e");
}

/// The way out of the README: a `try`/`catch` in a function declared at module level. The function is not a
/// component or a hook, and not inside one, so the component is compiled; the call stays a call (the compiler does
/// not inline a module-level function), and its result is tested on `text` (no stale value).
#[test]
fn a_catch_in_a_module_level_function_keeps_the_component_compiled() {
    let source = "function parse(text: string) {
    try {
        return { ok: true, value: JSON.parse(text) }
    } catch (e) {
        return { ok: false, error: (e as Error).message }
    }
}
export function useParsed(text: string) {
    const result = parse(text)
    return result
}
export function A({ text }: { text: string }) {
    const parsed = parse(text)
    return <p>{parsed.ok ? 'ok' : parsed.error}</p>
}
";
    let outcome = run(source);
    let code = compiled(&outcome);
    assert!(skipped(&outcome).is_empty(), "{outcome:?}");
    assert!(code.contains("function parse(text: string) {\n\ttry {"), "the helper changed:\n{code}");
    assert!(code.contains("catch (e) {\n\t\treturn {"), "the helper changed:\n{code}");
    assert!(code.contains("if ($[0] !== text) {"), "the call is not tested on its argument:\n{code}");
    assert!(code.contains("parse(text)"), "{code}");
    assert!(!code.contains("Symbol.for(\"react.memo_cache_sentinel\")) {\n\t\tt0 = parse"), "{code}");
}

/// A catch with no parameter, and a parameter that nothing uses: compiled.
#[test]
fn a_catch_whose_parameter_is_not_used_keeps_the_function_compiled() {
    for source in [
        "export function C({ run }) { try { run() } catch { return <p>failed</p> } return null }\n",
        "export function C({ run }) { try { run() } catch (e) { return <p>failed</p> } return null }\n",
    ] {
        let outcome = run(source);
        let code = compiled(&outcome);
        assert!(skipped(&outcome).is_empty(), "{source}: {outcome:?}");
        assert!(unresolved(code).is_subset(&unresolved(source)), "{code}");
    }
}

/// A copy of the parameter in a `const` is still a use of the parameter: no way out.
#[test]
fn a_copy_of_the_catch_parameter_does_not_keep_the_function_compiled() {
    let source = REASSIGN.replace(
        "error = 'wrapped:' + String(error)\n            setKept(() => () => error)",
        "const wrapped = 'wrapped:' + String(error)\n            setKept(() => () => wrapped)",
    );
    assert_ne!(source, REASSIGN);
    assert_only_declined(&source, "useWrap", "error");
}

/// In a file with one such function and one other component, the other component is compiled, and the declined
/// function is in the output as the app wrote it.
#[test]
fn the_other_functions_of_the_file_are_compiled() {
    let source = format!(
        "{REASSIGN}export function Hello({{ name }}: {{ name: string }}) {{\n    const text = `Hello ${{name}}`\n    return <p>{{text}}</p>\n}}\n"
    );
    let outcome = run(&source);
    let code = compiled(&outcome);
    assert_declined(&source, &outcome, "useWrap", "error");
    assert_eq!(skipped(&outcome).len(), 1, "{outcome:?}");
    assert!(code.contains("_c("), "{code}");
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
    assert_declined(source, &outcome, "Retry", "problem");
    assert!(code.contains("memo(({ go }: {\n\tgo: () => void;\n}) => <button"), "{code}");
    assert!(code.contains("export function Hello(t0)"), "{code}");
}
