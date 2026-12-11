//! The compile of nested closures does work in proportion to the depth, not to 2 to the power of the depth. The port's
//! `rename_variables` walked each inner function two times for each walk of the function around it (once from its
//! `visit_value`, once from the default `visit_hir_function`), so a function nested N deep was walked 2^(N-1) times.
//! The vendored copy has a local change (see `vendor/oxc_react_compiler/VENDORED.md`): the pass walks each inner
//! function once, and a counter of the walks lets this test count the work.
//!
//! The counter is for each thread, and the compile runs on the thread that calls it, so other tests of this binary
//! do not move it.
use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};

/// A component with `k` locals and an arrow nested `n` deep whose innermost body reads all `k`.
fn locals_in_nested_arrows(k: usize, n: usize) -> String {
    let locals: String = (0..k).map(|i| format!("    const v{i} = g({i})\n")).collect();
    let reads: Vec<String> = (0..k).map(|i| format!("v{i}")).collect();
    format!(
        "export function C({{ g }}) {{\n{locals}    const f = {}[{}]\n    return <p onClick={{f}}>x</p>\n}}\n",
        "() => ".repeat(n),
        reads.join(", ")
    )
}

/// The walks of inner functions in one compile of `source`, and the outcome.
fn walks_of(source: &str) -> (u64, Outcome) {
    let options = Options { jsx_in_js: false, outlining: Outlining::On };
    let before = oxc_react_compiler::hir_function_walks();
    let outcome = compile(&Input { name: "app/deep.tsx", source, map: false, options });
    (oxc_react_compiler::hir_function_walks() - before, outcome)
}

#[test]
fn each_nested_function_is_walked_once() {
    for n in [1, 2, 3, 8, 16, 40] {
        let (walks, outcome) = walks_of(&locals_in_nested_arrows(3, n));
        assert!(matches!(outcome, Outcome::Compiled { .. }), "n={n}: not compiled: {outcome:?}");
        assert_eq!(walks, u64::try_from(n).unwrap_or(u64::MAX), "n={n}");
    }
}

/// Two functions side by side at each level (a function and the function in its body, and a second one beside it):
/// each one is walked once.
#[test]
fn functions_beside_each_other_are_walked_once_each() {
    let source = "export function C({ g }) {\n    const a = g(1)\n    const f = () => [() => [() => a, () => a], () => a]\n    return <p onClick={f}>x</p>\n}\n";
    let (walks, outcome) = walks_of(source);
    assert!(matches!(outcome, Outcome::Compiled { .. }), "not compiled: {outcome:?}");
    // f, its two inner arrows, and the two arrows inside the first of them.
    assert_eq!(walks, 5);
}
