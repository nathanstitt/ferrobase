//! The comparison of native module lists (plan 4e, ruling 15).

use std::collections::BTreeSet;

/// The names of `new` that `current` lacks, sorted, each once (ruling 15).
#[must_use]
pub fn added_native_modules(current: &[String], new: &[String]) -> Vec<String> {
    let known: BTreeSet<&String> = current.iter().collect();
    let added: BTreeSet<&String> = new.iter().filter(|name| !known.contains(name)).collect();
    added.into_iter().cloned().collect()
}
