//! The auth of Ferrobase: the secrets, the password and token code, the sign-in flows, the mailer, the
//! HTTP routes of `/api/auth` and the control socket. The tasks of part 1c fill it in.
pub mod envfile;
pub mod error;
pub mod keys;
pub mod random;
pub mod secrets;
pub mod settings;

pub use error::{AuthError, AuthResult};
