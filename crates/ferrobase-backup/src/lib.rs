//! Backups of a deployment (part 1e-6).
//!
//! This task holds the backup key ([`key`]) and the encrypted file format ([`sealed`]). The text of an error or a
//! `Debug` of this crate never holds a key byte (ruling 24 of the plan).

pub mod copy;
pub mod error;
pub mod key;
pub mod sealed;

pub use error::BackupError;
pub use key::{BACKUP_KEY_ENV, BackupKey, KeyError};
