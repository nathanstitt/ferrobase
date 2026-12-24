//! The integration tests of ferrobase-pkg-mailproto, in one test binary: each module is one test file.

mod audit;
mod auth_results;
mod auth_spike;
mod decl;
mod deliver;
mod dns;
mod dnsbl;
mod extract;
mod filters_builtin;
mod filters_external;
mod filters_registry;
mod follow;
mod http;
mod instance;
mod listeners;
mod parse;
mod reconcile;
mod route;
mod rules;
mod schema;
mod seed;
mod smtp_data;
mod smtp_rcpt;
mod smtp_session;
mod smtp_tls;
mod test_routes;
