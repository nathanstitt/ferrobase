//! The auth of Ferrobase: the secrets, the password and token code, the sign-in flows, the mailer, the
//! HTTP routes of `/api/auth` and the control socket. The tasks of part 1c fill it in.

// The key file and the `.env` file are checked by their Unix mode and owner; there is no such check elsewhere.
#[cfg(not(unix))]
compile_error!(
    "ferrobase-auth builds on Unix systems only (Linux, macOS): the key and .env files are checked by their Unix mode and owner"
);

pub mod account;
pub mod api_tokens;
pub mod app_link;
pub mod app_passwords;
pub mod authenticator;
pub mod basic;
pub mod config_secrets;
pub mod control;
pub mod envfile;
pub mod error;
pub mod events;
pub mod events_read;
mod generations;
pub mod http;
pub mod impersonation;
pub mod invite;
pub mod json;
pub mod keys;
pub mod links;
pub mod mail;
mod mail_queue;
pub mod mail_tokens;
pub mod manage;
pub mod mfa;
pub mod names;
pub mod oidc;
pub mod operator;
pub mod operator_grants;
pub mod operator_settings;
pub mod ops;
pub mod otp;
pub mod package_sessions;
pub mod password;
pub mod push_devices;
pub mod random;
pub mod recovery;
pub mod schema;
pub mod secrets;
pub mod service;
pub mod sessions;
pub mod settings;
pub mod setup;
pub mod stepup;
#[cfg(feature = "test-support")]
pub mod test_provider;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod throttle;
pub mod tls_store;
pub mod token;
pub mod totp;
pub mod trim;
pub mod user_changes;

pub use authenticator::AuthAuthenticator;
pub use error::{AuthError, AuthResult};
pub use service::{Actor, Auth, AuthParts, Caller, ConfigView, Request, SessionAnswer, SignedIn};
pub use user_changes::UserChanges;
