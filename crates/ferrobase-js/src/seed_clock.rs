//! The module `ferrobase:seed-clock` (plan seed dates, rulings 1 and 11): the functions `at` and `dayAt` of `ctx.clock`.
//!
//! Its text is the file `client/src/seed-clock.js` of the client, so the server and a Node test run the same code. The
//! engine declares it before `ferrobase:runtime` (`Engine::start_runtime`), and the resolver lets only
//! `ferrobase:runtime` import it (`resolver.rs`). The module has no import and no state.

/// The name of the module.
pub(crate) const SEED_CLOCK_MODULE: &str = "ferrobase:seed-clock";

/// The text of the module.
pub(crate) const SEED_CLOCK_TEXT: &str = include_str!("../../../client/src/seed-clock.js");
