//! A file with a `"use no memo"` directive at its top is not given to the compiler: it is the user's way out of a
//! file that the compiler takes a long time on (a large component with deep nesting, see "Known limits of the port"
//! in the crate's documentation). The proof reads the compiler's counters for the whole process: a compile moves them, and a bound
//! one step above their value before the call discards each compile that runs.
//!
//! The test runs alone in a child process (`support::alone`): the tests of one binary run on parallel threads, and a
//! compile on another thread would move the counters between the reads of a test.
use ferrobase_react_compiler::{Bounds, Counters, Input, Options, Outcome, Outlining, compile_within, counters};

use crate::support;

/// A component with `k` locals and an arrow nested `n` deep whose innermost body reads all `k`: the shape whose
/// compile time grows fast with `n`.
fn locals_in_nested_arrows(k: usize, n: usize) -> String {
    let locals: String = (0..k).map(|i| format!("    const v{i} = g({i})\n")).collect();
    let reads: Vec<String> = (0..k).map(|i| format!("v{i}")).collect();
    format!(
        "export function C({{ g }}) {{\n{locals}    const f = {}[{}]\n    return <p onClick={{f}}>x</p>\n}}\n",
        "() => ".repeat(n),
        reads.join(", ")
    )
}

#[test]
fn a_file_level_opt_out_skips_the_compiler_and_a_function_level_one_does_not() {
    support::alone(
        module_path!(),
        "a_file_level_opt_out_skips_the_compiler_and_a_function_level_one_does_not",
        file_level_opt_out_skips_the_compiler,
    );
}

fn file_level_opt_out_skips_the_compiler() {
    let options = Options { jsx_in_js: false, outlining: Outlining::On };
    let deep = locals_in_nested_arrows(20, 12);
    let start = counters();
    let tight = Bounds::new(Counters { value: start.value + 1, ..Bounds::SAFE.limits() });

    for directive in ["'use no memo'", "\"use no forget\""] {
        let source = format!("{directive}\n{deep}");
        let outcome = compile_within(&tight, &Input { name: "app/deep.tsx", source: &source, map: false, options });
        assert_eq!(outcome, Outcome::Unchanged { skipped: vec![], notes: vec![], opted_out: 1 }, "{directive}");
        assert_eq!(counters(), start, "{directive}: the compiler ran");
    }

    // The directive in the function does not stop the compiler: it compiles the function and drops the result, as the
    // Babel plugin does. With the same bound, its result is discarded.
    let in_function = deep.replacen("{ g }) {\n", "{ g }) {\n    'use no memo'\n", 1);
    let outcome = compile_within(&tight, &Input { name: "app/deep.tsx", source: &in_function, map: false, options });
    assert!(matches!(&outcome, Outcome::Failed { reason } if reason.contains("discarded")), "{outcome:?}");
    assert!(counters().value > start.value);
}
