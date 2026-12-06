//! The safe range of a process: see "Known limits of the port" in the crate's documentation.
use std::sync::atomic::{AtomicU64, Ordering};

/// The charge of a compile of `len` bytes of source: the length, but at least [`MIN_CHARGE`].
#[must_use]
pub fn charge_of(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX).max(MIN_CHARGE)
}

/// The least charge of a compile: a small file still has the fixed work of a compile.
pub const MIN_CHARGE: u64 = 4096;

/// The charges that one process may use: see "Known limits of the port" for its derivation.
pub const SAFE_BUDGET: u64 = 1 << 30;

/// The start of the reason of an [`crate::Outcome::Failed`] of a compile that the budget refused. The file was not
/// compiled; a cache must not keep the outcome.
pub const LIMIT_REASON: &str =
    "not compiled: this process has compiled as much source as React Compiler can safely compile in one process; ";

/// A budget of charges ([`charge_of`]): the process has one ([`SAFE_BUDGET`]); a test makes a small one.
#[derive(Debug)]
pub struct Budget {
    used: AtomicU64,
    limit: u64,
}

impl Budget {
    /// A budget of `limit` charges, none used.
    #[must_use]
    pub const fn new(limit: u64) -> Self {
        Self { used: AtomicU64::new(0), limit }
    }

    /// Whether the budget has charges left: the process is inside its safe range.
    #[must_use]
    pub fn is_inside(&self) -> bool {
        self.used.load(Ordering::Relaxed) < self.limit
    }

    /// Takes the charge of a compile of `len` bytes; `false` (and nothing taken) when it does not fit.
    pub(crate) fn take(&self, len: usize) -> bool {
        let charge = charge_of(len);
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| used.checked_add(charge).filter(|after| *after <= self.limit))
            .is_ok()
    }
}

/// The budget of this process, which [`crate::compile`] uses.
pub(crate) static PROCESS: Budget = Budget::new(SAFE_BUDGET);
