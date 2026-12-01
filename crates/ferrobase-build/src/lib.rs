//! Builds with Rolldown, with no Node: the server-code bundle, each package's schema bundle and the web SPA.
mod assets;
mod css;
mod diagnostic;
mod env;
mod error;
mod output;
mod public;
mod quickjs;
mod resolve;
mod routes;
mod schema_bundle;
mod server_bundle;
mod sources;
mod tailwind;
mod uniwind;
mod web;

pub use diagnostic::Diagnostic;
pub use env::{BuildEnv, PUBLIC_PREFIX, process_environment};
pub use error::BuildError;
pub use output::{
    BuildManifest, BuildOptions, Cancel, FORMAT_VERSION, FileEntry, ManifestError, PIPELINE_VERSION, SourceMaps, read_manifest,
};
pub use quickjs::{MEMORY_LIMIT, ScriptError};
pub use routes::{Route, RouteKind, RouteScan, route_table_module, scan_routes};
pub use schema_bundle::{build_schema_bundle, build_schema_bundle_at};
pub use server_bundle::build_server_bundle;
pub use web::{EntryCss, WebOutput, build_web, one_artifact_stub, tailwind_entry_css};
