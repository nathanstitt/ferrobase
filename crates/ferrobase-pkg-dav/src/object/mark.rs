//! The index mark (spec 16.3, ruling 6): the first 32 hex characters of the SHA-256 of the canonical JSON of the index
//! values. The canonical JSON is an object with the spec's keys that the entry maps, in byte order, each value as the
//! column stores it (`null` for none), with no whitespace. A key that the entry does not map is not in it, so the mark
//! does not change when the app renames a column. `rrule` is in the one form of `calcard` (`normalize_rrule`).

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::IndexValues;
use crate::caldav::series::normalize_rrule;

/// The canonical JSON of `values` for the keys `mapped` (ruling 6). The text is built here, not by `serde_json::Map`:
/// the workspace turns on `preserve_order`, so a map keeps the order in which its keys came.
#[must_use]
pub fn canonical_json(values: &IndexValues, mapped: &[&'static str]) -> String {
    let mut keys = mapped.to_vec();
    keys.sort_unstable();
    keys.dedup();
    let mut out = String::from("{");
    for (at, key) in keys.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        out.push_str(&Value::String((*key).to_string()).to_string());
        out.push(':');
        let value = values.0.get(key).unwrap_or(&Value::Null);
        // A rule in another part order is the same rule: the mark reads its one form; a rule that does not parse stays.
        let rrule = match (*key, value) {
            ("rrule", Value::String(rule)) => normalize_rrule(rule).map(Value::String),
            _ => None,
        };
        out.push_str(&rrule.as_ref().unwrap_or(value).to_string());
    }
    out.push('}');
    out
}

/// The mark of `values` for the keys `mapped`: 32 hex characters.
#[must_use]
pub fn mark_of(values: &IndexValues, mapped: &[&'static str]) -> String {
    let digest = Sha256::digest(canonical_json(values, mapped).as_bytes());
    let mut out = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// True when the stored mark `stored` is the mark `current` of the current index values. An empty stored mark is not
/// equal to any mark: the read goes to the merge (ruling P3).
#[must_use]
pub fn mark_is_current(stored: &str, current: &str) -> bool {
    !stored.is_empty() && stored == current
}
