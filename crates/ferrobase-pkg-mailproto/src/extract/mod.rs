//! The text of the attachments of a message (spec 10.6): the adapter to the convert worker of the app (Task 11b), the
//! built-in extractors of the server process, the `mailproto.extract` registry, and the job (Task 12).
pub mod adapter;
pub mod builtin;
#[cfg(feature = "test-support")]
pub mod fake;
pub mod job;
pub mod registry;
