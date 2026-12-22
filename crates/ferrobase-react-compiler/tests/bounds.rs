//! The safe range of a process ([`Bounds`]): the port's three counters for the whole process are never reset, and
//! past their limits a compile can be wrong with no panic. The crate reads the real counters ([`counters`]) before
//! and after each compile: a compile that starts at or above a bound is refused and not run; a compile that ends at
//! or above a bound is discarded. Both are [`Outcome::Failed`] with [`LIMIT_REASON`].
//!
//! The test runs alone in a child process (`support::alone`): the tests of one binary run on parallel threads, and a
//! compile on another thread would move the counters between the reads of a test.
use ferrobase_react_compiler::{Bounds, Counters, Input, LIMIT_REASON, Options, Outcome, Outlining, compile_within, counters};

use crate::support;

const OPTIONS: Options = Options { jsx_in_js: false, outlining: Outlining::On };
const COMPONENT: &str = "export function A({ x }) {\n    const y = [x]\n    return <p>{y}</p>\n}\n";

fn input(source: &str) -> Input<'_> {
    Input { name: "app/a.tsx", source, map: false, options: OPTIONS }
}

/// A component with `k` locals and an arrow nested `n` deep whose innermost body reads all `k`: each level of the
/// nest captures each local, so the value counter takes about `k × n` steps for about `k × 22` bytes.
fn locals_in_nested_arrows(k: usize, n: usize) -> String {
    let locals: String = (0..k).map(|i| format!("    const v{i} = g({i})\n")).collect();
    let reads: Vec<String> = (0..k).map(|i| format!("v{i}")).collect();
    format!(
        "export function C({{ g }}) {{\n{locals}    const f = {}[{}]\n    return <p onClick={{f}}>x</p>\n}}\n",
        "() => ".repeat(n),
        reads.join(", ")
    )
}

fn limited(outcome: Outcome) -> String {
    let Outcome::Failed { reason } = outcome else { panic!("not refused: {outcome:?}") };
    assert!(reason.starts_with(LIMIT_REASON), "{reason}");
    assert!(reason.contains("restart"), "{reason}");
    reason
}

#[test]
fn the_real_counters_bound_each_compile_before_and_after() {
    support::alone(module_path!(), "the_real_counters_bound_each_compile_before_and_after", real_counters_bound_each_compile);
}

fn real_counters_bound_each_compile() {
    // The safe bounds hold half of the range of each counter below its wrap point.
    assert_eq!(Bounds::SAFE, Bounds::new(Counters { value: 1 << 30, shape: 1 << 31, reference: 1 << 31 }));
    assert!(Bounds::SAFE.hold(counters()));

    // The real counters move with a compile: the value counter for each captured value, the shape counter for the
    // shapes of the compile.
    let before = counters();
    assert!(matches!(compile_within(&Bounds::SAFE, &input(COMPONENT)), Outcome::Compiled { .. }));
    let after = counters();
    assert!(after.value > before.value && after.shape > before.shape, "{before:?} -> {after:?}");

    // A counter at its bound before the compile: the compile is refused and not run (the counters do not move).
    for at in [
        Counters { value: after.value, ..Bounds::SAFE.limits() },
        Counters { shape: after.shape, ..Bounds::SAFE.limits() },
        Counters { reference: after.reference, ..Bounds::SAFE.limits() },
    ] {
        let reason = limited(compile_within(&Bounds::new(at), &input(COMPONENT)));
        assert!(reason.contains("refused"), "{reason}");
        assert_eq!(counters(), after, "a refused compile ran");
    }

    // A compile that crosses the bound of the value counter: it runs, and its result is discarded.
    let start = counters();
    let crossing = Bounds::new(Counters { value: start.value + 1, ..Bounds::SAFE.limits() });
    let reason = limited(compile_within(&crossing, &input(COMPONENT)));
    assert!(reason.contains("discarded"), "{reason}");
    assert!(counters().value > start.value + 1);

    // The input that no estimate from the size of the source can bound: K locals that arrows nested N deep capture.
    // Its steps of the value counter are counted. (A measured file of the corpus took at most 0.0785 steps for each
    // byte; this one takes about 0.45, six times more, and the rate grows with N.)
    let source = locals_in_nested_arrows(200, 10);
    let start = counters();
    assert!(matches!(compile_within(&Bounds::SAFE, &input(&source)), Outcome::Compiled { .. }));
    let steps = counters().value - start.value;
    let bytes = u32::try_from(source.len()).unwrap();
    assert!(steps >= 2000, "{steps} steps of the value counter for {bytes} bytes");
    assert!(steps * 4 > bytes, "{steps} steps for {bytes} bytes: more than 3 times the most of the corpus");
    // The same input crosses a bound that its size would not reach: it is discarded.
    let start = counters();
    let crossing = Bounds::new(Counters { value: start.value + 1000, ..Bounds::SAFE.limits() });
    let reason = limited(compile_within(&crossing, &input(&source)));
    assert!(reason.contains("discarded"), "{reason}");
}
