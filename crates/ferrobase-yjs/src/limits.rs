//! The decode limits of the documents of the server (spec ruling 25).

pub use y_octo::ReadLimits;

/// The decode limits of each update and each state (owner, 2026-12-22).
pub const PRODUCTION_READ_LIMITS: ReadLimits = ReadLimits {
    max_input_bytes: 128 << 20,
    max_structs: 1_000_000,
    max_clients: 10_000,
    max_collection_entries: 2_000_000,
    max_any_depth: 128,
    max_content_bytes: 128 << 20,
};

/// The integration step budget that y-octo takes from `max_structs` (32 steps for each struct): 32,000,000.
pub const INTEGRATION_STEPS: u64 = 32 * 1_000_000;
