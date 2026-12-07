//! The safe range of a process: see "Known limits of the port" in the crate's documentation.

/// The values of the port's three counters for the whole process. The first recorded local change of the vendored
/// copy makes them readable (`vendor/oxc_react_compiler/VENDORED.md`, "Local changes", change 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    /// `NEXT_VALUE_ID` (`infer_mutation_aliasing_effects.rs`): it must stay below 2^31.
    pub value: u32,
    /// The counter of `next_anon_id` (`object_shape.rs`): it wraps at 2^32.
    pub shape: u32,
    /// `REF_ID_COUNTER` (`validate_no_ref_access_in_render.rs`): it wraps at 2^32.
    pub reference: u32,
}

/// The values of the three counters now. On other threads, compiles can move them at the same time.
#[must_use]
pub fn counters() -> Counters {
    Counters {
        value: oxc_react_compiler::next_value_id(),
        shape: oxc_react_compiler::shape_counter(),
        reference: oxc_react_compiler::ref_id_counter(),
    }
}

/// A bound for each counter: the process is inside its safe range while each counter is below its bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    limits: Counters,
}

impl Bounds {
    /// The bounds of the process: half of the range of each counter below its wrap point (2^30 of the 2^31 values of
    /// `NEXT_VALUE_ID`, 2^31 of the 2^32 values of the two others). The other half is the margin for the compiles
    /// that were inside the range when they started.
    pub const SAFE: Bounds = Bounds::new(Counters { value: 1 << 30, shape: 1 << 31, reference: 1 << 31 });

    /// Bounds with the limits `limits` (a test gives low ones).
    #[must_use]
    pub const fn new(limits: Counters) -> Self {
        Self { limits }
    }

    /// The limit of each counter.
    #[must_use]
    pub const fn limits(&self) -> Counters {
        self.limits
    }

    /// Whether each counter of `counters` is below its bound.
    #[must_use]
    pub fn hold(&self, counters: Counters) -> bool {
        counters.value < self.limits.value && counters.shape < self.limits.shape && counters.reference < self.limits.reference
    }
}

/// The start of the reason of an [`crate::Outcome::Failed`] of a compile outside the safe range: it was refused
/// before it ran, or its result was discarded. The file was not compiled; a cache must not keep the outcome.
pub const LIMIT_REASON: &str =
    "not compiled: this process has used as much of React Compiler's counters as it can safely use in one process; ";
