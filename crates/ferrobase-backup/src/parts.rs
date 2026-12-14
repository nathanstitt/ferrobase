//! The registry of backup parts (ruling 13 of the plan).
//!
//! A part keeps data out of the main database. The registry refuses a name and a place that could name a file outside the
//! part: the place of a part is where a restore writes its file, so it is checked here, once.

use crate::BackupError;
use crate::manifest::short_part_name_is_valid;
use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;

/// The files of the data directory that no part may take as its place (1c section 10, ruling 12).
const FORBIDDEN_PLACES: [&str; 7] =
    ["lock", "secret.key", "secret.key.new", "secret.key.to-env", "ferrobase.toml", "captured-mail.jsonl", ".env"];
/// The first segments that no place may have: the database and the files of the data directory.
const FORBIDDEN_FIRST_SEGMENTS: [&str; 2] = ["db", "files"];

/// A part that keeps data out of the main database (ruling 13).
pub trait BackupSource: Send + Sync {
    /// The place of the part's file in the data directory (relative).
    fn place(&self) -> &Path;
    /// Writes one consistent file of the part's data into `out`.
    ///
    /// # Errors
    /// The part could not write its data.
    fn snapshot(&self, out: &mut std::fs::File) -> std::io::Result<()>;
}

/// The registered parts, in name order.
#[derive(Default, Clone)]
pub struct BackupParts {
    parts: BTreeMap<String, Arc<dyn BackupSource>>,
}

impl BackupParts {
    /// Registers a part. Refuses a name or a place that ruling 12 refuses, and a name given two times.
    ///
    /// # Errors
    /// `BackupError::BadName`.
    pub fn register(&mut self, name: &str, source: Arc<dyn BackupSource>) -> Result<(), BackupError> {
        if !short_part_name_is_valid(name) || !place_is_valid(source.place()) || self.parts.contains_key(name) {
            return Err(BackupError::BadName);
        }
        self.parts.insert(name.to_string(), source);
        Ok(())
    }

    /// The parts, in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Arc<dyn BackupSource>)> {
        self.parts.iter().map(|(name, source)| (name.as_str(), source))
    }

    /// Whether no part is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }
}

/// A relative path of plain segments `[A-Za-z0-9._-]+` that is not `.` or `..`, is not below `db` or `files`, and is none
/// of the forbidden files.
fn place_is_valid(place: &Path) -> bool {
    let mut segments = Vec::new();
    for component in place.components() {
        let Component::Normal(segment) = component else { return false };
        let Some(segment) = segment.to_str() else { return false };
        let plain = !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !plain || segment == "." || segment == ".." {
            return false;
        }
        segments.push(segment);
    }
    // `Path::components` drops a `//` or a `/./`: the text must be what the components give.
    let rebuilt = segments.join("/");
    let Some(first) = segments.first() else { return false };
    place.to_str() == Some(rebuilt.as_str())
        && !FORBIDDEN_FIRST_SEGMENTS.contains(first)
        && !(segments.len() == 1 && FORBIDDEN_PLACES.contains(first))
}
