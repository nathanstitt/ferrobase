//! `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`): the change source of the dev session and the
//! file watcher that is the change source of the product, the rules of what goes to a page, and the events.
pub mod change;
pub mod classify;
pub mod events;
pub mod rules;
pub mod watcher;
