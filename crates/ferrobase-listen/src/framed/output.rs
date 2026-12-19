//! The output buffer of one connection (spec 8.9). Task 3 fills it.

/// The output of one connection. This stage holds no bytes.
#[derive(Debug, Default)]
pub struct Output {}

impl Output {
    /// An empty output.
    #[must_use]
    pub fn new() -> Output {
        Output {}
    }
}

/// Why a write has no effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    /// The connection is gone.
    #[error("the connection is gone")]
    Gone,
}
