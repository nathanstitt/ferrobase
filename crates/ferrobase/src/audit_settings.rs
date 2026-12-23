//! The settings of the retention of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 6):
//! `audit.keepDays` and `audit.maxPerRecord`. Each is a deployment value of the org. A value out of its range stops the
//! start; the message names the key and its source.
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry};

use crate::serve_settings::whole;

/// The default of `audit.keepDays`.
pub const DEFAULT_KEEP_DAYS: u32 = 180;

/// The most that `audit.keepDays` takes.
pub const MAX_KEEP_DAYS: u32 = 3650;

/// The default of `audit.maxPerRecord`.
pub const DEFAULT_MAX_PER_RECORD: u32 = 1000;

/// The least that `audit.maxPerRecord` takes.
pub const MIN_MAX_PER_RECORD: u32 = 10;

/// The most that `audit.maxPerRecord` takes.
pub const MAX_MAX_PER_RECORD: u32 = 100_000;

/// The keys `audit.keepDays` and `audit.maxPerRecord`. `serve_settings::registry()` adds them.
pub const KEYS: &[KeySpec] = &[
    KeySpec { key: "audit.keepDays", place: Place::Deployment, repeat: false, level: Level::Org },
    KeySpec { key: "audit.maxPerRecord", place: Place::Deployment, repeat: false, level: Level::Org },
];

/// How long the trim keeps the rows of the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditSettings {
    /// `audit.keepDays`: a row older than this many days goes.
    pub keep_days: u32,
    /// `audit.maxPerRecord`: the newest rows of each record that stay.
    pub max_per_record: u32,
}

impl Default for AuditSettings {
    fn default() -> Self {
        AuditSettings { keep_days: DEFAULT_KEEP_DAYS, max_per_record: DEFAULT_MAX_PER_RECORD }
    }
}

impl AuditSettings {
    /// The settings from the layers: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that is not a whole number in the range of its key; the message names the key and its source.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<AuditSettings> {
        let of = |key: &str, min: u32, max: u32, default: u32| -> anyhow::Result<u32> {
            match whole(layers, registry, key, u64::from(min), u64::from(max))? {
                Some((value, _)) => Ok(u32::try_from(value)?),
                None => Ok(default),
            }
        };
        Ok(AuditSettings {
            keep_days: of("audit.keepDays", 1, MAX_KEEP_DAYS, DEFAULT_KEEP_DAYS)?,
            max_per_record: of("audit.maxPerRecord", MIN_MAX_PER_RECORD, MAX_MAX_PER_RECORD, DEFAULT_MAX_PER_RECORD)?,
        })
    }
}
