//! Backups of a deployment (part 1e-6).
//!
//! This crate holds the backup key ([`key`]), the encrypted file format ([`sealed`]), the database copy ([`copy`]), the
//! manifest ([`manifest`]), the registry of parts ([`parts`]), the targets ([`target`]) and the set writer ([`writer`]).
//! The text of an error or a `Debug` of this crate never holds a key byte (ruling 24 of the plan).

pub mod copy;
pub mod error;
pub mod key;
pub mod manifest;
pub mod parts;
pub mod prune;
pub mod restore;
pub mod s3_target;
pub mod sealed;
pub mod target;
pub mod writer;

pub use error::BackupError;
pub use key::{BACKUP_KEY_ENV, BackupKey, KeyError};
pub use prune::{PruneReport, prune, read_sealed_manifest};
pub use restore::{RestoreArgs, RestoreReport, restore};
pub use s3_target::S3Target;
