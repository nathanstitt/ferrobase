//! The change source of a dev session (spec, sections 6 and 7): where the session gets the batches of changed files.
//! The product uses the file watcher (`super::watcher`); a test gives whole batches itself.
use std::{future::Future, pin::Pin};

pub use ferrobase_build::dev::{ChangeKind, FileChange};

/// The batches that wait, oldest first. Never empty.
pub type Waiting = Vec<Vec<FileChange>>;

/// Where the session gets its changes.
pub trait ChangeSource: Send {
    /// The batches that wait now; when none waits, the next one. `None` when the source ended.
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<Waiting>> + Send + '_>>;
}
