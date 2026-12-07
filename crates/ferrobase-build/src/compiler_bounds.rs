//! Bounds at zero for React Compiler's counters, for the tests of a build that crosses a bound (feature
//! `test-support`). A real process crosses a bound only after a very large number of compiles, so a test that must see
//! the warning `react_compiler_restart` of a whole build sets the bounds of its own thread to zero.
use std::cell::Cell;

use ferrobase_react_compiler::{Bounds, Counters};

thread_local! {
    static ZERO: Cell<bool> = const { Cell::new(false) };
}

/// While this guard lives, each React Compiler step that a build makes on this thread has its bounds at zero: each
/// counter is at its bound, so the step compiles no file, and the build gives the warning `react_compiler_restart`.
/// Run the build on this thread (a current-thread runtime).
#[derive(Debug)]
#[must_use = "the bounds are zero only while the guard lives"]
pub struct ZeroBounds(());

/// Sets the bounds of the steps on this thread to zero until the guard drops. See [`ZeroBounds`].
pub fn zero_bounds() -> ZeroBounds {
    ZERO.with(|zero| zero.set(true));
    ZeroBounds(())
}

impl Drop for ZeroBounds {
    fn drop(&mut self) {
        ZERO.with(|zero| zero.set(false));
    }
}

/// The bounds of a step made on this thread now: zero while a [`ZeroBounds`] lives, else [`Bounds::SAFE`].
pub(crate) fn current() -> Bounds {
    if ZERO.with(Cell::get) { Bounds::new(Counters { value: 0, shape: 0, reference: 0 }) } else { Bounds::SAFE }
}
