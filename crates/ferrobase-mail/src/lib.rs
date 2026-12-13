//! Mail for Ferrobase (part 1e-3): the templates of mail, the message builder, the SMTP sender and, with the feature
//! `test-support`, an SMTP sink. This crate depends on no other crate of the workspace.

pub mod message;
#[cfg(feature = "test-support")]
pub mod sink;
pub mod templates;
