//! The registry of backup parts (ruling 13 of the plan).
//!
//! A part keeps data out of the main database. The place of a part is where a restore writes its file, so the registry
//! checks it once, with an allow list: the place is lower-case plain segments, and its first segment is the name of the
//! part (a directory `<name>/...`) or the name with an extension (`<name>.<ext>`). A part can name nothing else, and the
//! reserved places of the data directory are refused even then (a part named `db`, `lock` or `secret`).

use crate::BackupError;
use crate::manifest::short_part_name_is_valid;
use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;

/// The first segments that no place may have: the places of the data directory (ruling 12 and 1c section 10), and the
/// places of the backup and the restore.
const RESERVED_FIRST_SEGMENTS: [&str; 20] = [
    "ota",
    "reloads",
    "native",
    "hermes",
    "data.sqlite",
    "db",
    "files",
    "build",
    "cache",
    "update",
    "updates",
    "backups",
    "restore",
    "replaced",
    "lock",
    "secret.key",
    "secret.key.new",
    "secret.key.to-env",
    "ferrobase.toml",
    "captured-mail.jsonl",
];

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
        if !short_part_name_is_valid(name) || !place_is_valid(name, source.place()) || self.parts.contains_key(name) {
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

/// A relative path of segments `[a-z0-9._-]+` (not `.` or `..`, no non-ASCII byte, so a case-insensitive or a
/// normalizing file system cannot map it to another name), whose first segment is `name` or `name.<ext>`, and is not a
/// reserved place.
fn place_is_valid(name: &str, place: &Path) -> bool {
    let mut segments = Vec::new();
    for component in place.components() {
        let Component::Normal(segment) = component else { return false };
        let Some(segment) = segment.to_str() else { return false };
        let plain = !segment.is_empty()
            && segment.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-'));
        if !plain || segment == "." || segment == ".." {
            return false;
        }
        segments.push(segment);
    }
    // `Path::components` drops a `//` or a `/./`: the text must be what the components give.
    let rebuilt = segments.join("/");
    let Some(first) = segments.first() else { return false };
    let own = *first == name || first.strip_prefix(name).is_some_and(|rest| rest.starts_with('.') && rest.len() > 1);
    place.to_str() == Some(rebuilt.as_str()) && own && !RESERVED_FIRST_SEGMENTS.contains(first)
}
