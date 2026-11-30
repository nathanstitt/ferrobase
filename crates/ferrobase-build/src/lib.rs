//! Builds with Rolldown, with no Node: the server-code bundle and the web SPA.
mod server_bundle;
mod web;

pub use server_bundle::build_server_bundle;
pub use web::{build_web, WebOutput};
