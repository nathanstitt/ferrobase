//! Builds with Rolldown, with no Node: the server-code bundle and the web SPA.
mod error;
mod server_bundle;
mod web;

pub use error::BuildError;
pub use server_bundle::build_server_bundle;
pub use web::{WebOutput, build_web};
