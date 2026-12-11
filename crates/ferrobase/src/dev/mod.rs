//! `ferrobase dev` (`docs/specs/2026-12-07-build-5d-web-dev-design.md`): the change source of the dev session and the
//! file watcher that is the change source of the product, the rules of what goes to a page, the events, the frames of
//! the dev socket, the checks of a request, the site in memory, the dev sockets, and the session with its loop.
pub mod change;
pub mod classify;
pub mod clients;
pub mod events;
pub mod frames;
pub mod guard;
pub mod rules;
pub mod session;
pub mod site;
pub mod watcher;
