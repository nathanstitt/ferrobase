//! The safe range of a process ([`Budget`]): the port's counters for the whole process are never reset, and past
//! their limits a compile can be wrong with no panic. A budget charges each compile before it runs, and refuses a
//! compile that would leave the range, with [`LIMIT_REASON`] and without compiling.
use ferrobase_react_compiler::{
    Budget, Input, LIMIT_REASON, MIN_CHARGE, Options, Outcome, Outlining, SAFE_BUDGET, charge_of, compile_within,
};

const OPTIONS: Options = Options { jsx_in_js: false, outlining: Outlining::On };
const COMPONENT: &str = "export function A({ x }) {\n    const y = [x]\n    return <p>{y}</p>\n}\n";

fn input(source: &str) -> Input<'_> {
    Input { name: "app/a.tsx", source, map: false, options: OPTIONS }
}

#[test]
fn a_compile_is_charged_its_size_with_a_minimum() {
    assert_eq!(charge_of(0), MIN_CHARGE);
    assert_eq!(charge_of(10), MIN_CHARGE);
    assert_eq!(charge_of(100_000), 100_000);
}

#[test]
fn a_compile_past_the_budget_is_refused_and_not_run() {
    let budget = Budget::new(2 * MIN_CHARGE);
    assert!(budget.is_inside());
    for _ in 0..2 {
        assert!(matches!(compile_within(&budget, &input(COMPONENT)), Outcome::Compiled { .. }));
    }
    assert!(!budget.is_inside(), "the budget is used up");
    let Outcome::Failed { reason } = compile_within(&budget, &input(COMPONENT)) else { panic!("compiled past the budget") };
    assert!(reason.starts_with(LIMIT_REASON), "{reason}");
    assert!(reason.contains("restart"), "{reason}");
    // A refused compile is not charged.
    assert!(!budget.is_inside());
}

#[test]
fn a_big_file_that_does_not_fit_is_refused_while_a_small_one_fits() {
    let budget = Budget::new(3 * MIN_CHARGE);
    let big = format!("{COMPONENT}{}", " ".repeat(usize::try_from(3 * MIN_CHARGE).unwrap()));
    assert!(matches!(compile_within(&budget, &input(COMPONENT)), Outcome::Compiled { .. }));
    let Outcome::Failed { reason } = compile_within(&budget, &input(&big)) else { panic!("compiled past the budget") };
    assert!(reason.starts_with(LIMIT_REASON), "{reason}");
    assert!(budget.is_inside());
    assert!(matches!(compile_within(&budget, &input(COMPONENT)), Outcome::Compiled { .. }));
}

#[test]
fn the_process_budget_holds_a_build_with_a_wide_margin() {
    // The derivation in the crate's documentation: 2^30 charged bytes, at most 0.0785 steps of the value counter for
    // each charged byte on the corpus, is about 8.4e7 steps, against its limit of 2^31.
    assert_eq!(SAFE_BUDGET, 1 << 30);
    assert_eq!(MIN_CHARGE, 4096);
}
