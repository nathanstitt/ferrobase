//! The integration tests of the auth crate, in one test binary: each former test file is a module. The log capture
//! that several modules read (`log_lines`) is a module of the crate root, once: one subscriber for the process, and a
//! test reads only the lines of its own span.

mod log_lines;

mod account;
mod api_tokens;
mod app_password_revoke;
mod app_passwords;
mod basic;
mod basic_cache;
mod config_secrets;
mod config_secrets_table;
mod control;
mod control_extra;
mod csrf;
mod deleted_sign_in;
mod events;
mod groups;
mod guard;
mod http1_only;
mod http_layer;
mod impersonation;
mod invite;
mod key_fits;
mod known_roles;
mod mail_flows;
mod mail_templates;
mod manage;
mod mfa;
mod oauth_flow;
mod oauth_kinds;
mod oidc;
mod otp;
mod owner_role_start;
mod package_keys;
mod package_users;
mod password;
mod plain_http_native;
mod provider_proxy;
mod push_devices;
mod recovery;
mod revoke;
mod rotate_master;
mod schema;
mod secrets;
mod seed_user;
mod sessions;
mod settings;
mod setup;
mod sign_in;
mod socket;
mod stepup;
mod tls_store;
mod totp;
mod trim;
mod whole;
