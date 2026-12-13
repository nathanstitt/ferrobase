//! Mail for Ferrobase (part 1e-3): the templates of mail, the message builder, the SMTP sender and, with the feature
//! `test-support`, an SMTP sink. This crate depends on no other crate of the workspace.

/// The message type of `smtp::SmtpSender::send` and the address type of the builder, so that a caller needs no
/// `lettre` dependency of its own.
pub use lettre::{Address, Message};

pub mod message;
#[cfg(feature = "test-support")]
pub mod sink;
pub mod smtp;
pub mod templates;
