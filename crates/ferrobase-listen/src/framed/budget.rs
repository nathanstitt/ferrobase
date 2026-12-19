//! The byte budget that all connections of one listener share (spec 8.10). Task 3 fills it.

/// The bytes that the connections of one listener can hold at one time. This stage keeps only the size.
#[derive(Debug)]
pub struct ByteBudget {
    bytes: usize,
}

impl ByteBudget {
    /// A budget of `bytes`.
    #[must_use]
    pub fn new(bytes: usize) -> ByteBudget {
        ByteBudget { bytes }
    }

    /// The size of the budget.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.bytes
    }
}
