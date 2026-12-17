//! The fault seam of an operation (feature `test-support`, ruling 46 of plan 4c): `FERROBASE_TEST_OP_FAULT` names one
//! step that fails. The variable is read at each step, never kept in a static: a test sets it on the command of the child.

/// The variable that names the fault.
pub const FAULT_VARIABLE: &str = "FERROBASE_TEST_OP_FAULT";

/// A step that fails on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpFault {
    /// The plan of step 1 fails.
    Plan,
    /// The build of step 3 fails.
    Build,
    /// The load of the pool of step 4 fails.
    Load,
    /// The memory check finds no free memory.
    Memory,
    /// The backup of step 5 fails.
    Backup,
    /// The migration transaction fails before its commit.
    Migrate,
    /// The publish of step 7 fails (a live operation).
    Publish,
    /// The process kills itself inside the migration transaction.
    KillInHold,
    /// The migration transaction waits for a line on stdin.
    HoldGate,
    /// A ledger row is added after step 1, so the hold finds another ledger.
    Stale,
    /// A `_packages` row changes its version after step 1, so the hold finds other rows.
    StalePackages,
}

impl OpFault {
    fn parse(text: &str) -> Option<OpFault> {
        Some(match text {
            "plan" => OpFault::Plan,
            "build" => OpFault::Build,
            "load" => OpFault::Load,
            "memory" => OpFault::Memory,
            "backup" => OpFault::Backup,
            "migrate" => OpFault::Migrate,
            "publish" => OpFault::Publish,
            "kill_in_hold" => OpFault::KillInHold,
            "hold_gate" => OpFault::HoldGate,
            "stale" => OpFault::Stale,
            "stale_packages" => OpFault::StalePackages,
            _ => return None,
        })
    }
}

/// True when the variable names `fault` now.
#[must_use]
pub fn is(fault: OpFault) -> bool {
    std::env::var(FAULT_VARIABLE).ok().as_deref().and_then(OpFault::parse) == Some(fault)
}
