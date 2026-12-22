//! The copies of one message (spec 15.2, 15.4): the target of each copy. Task 7 adds the store of a copy.

use crate::model::SpecialFolder;

/// One copy of a message: the mailbox that gets it, the address that it came to, and the state row of each member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTarget {
    /// The id of the mailbox.
    pub mailbox: String,
    /// The id of the `addresses` row of the first recipient in RCPT order that reached the mailbox; `None` for a copy to
    /// an admin's mailbox for `postmaster@` or `abuse@` with no row (ruling 30).
    pub delivered_to: Option<String>,
    /// The state row of each user of the mailbox, one for each user.
    pub users: Vec<StateTarget>,
}

/// The state row of one user for one copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateTarget {
    /// The id of the user.
    pub user: String,
    /// The special folder of the row.
    pub folder: SpecialFolder,
    /// The `seen` flag of the row.
    pub seen: bool,
    /// The `flagged` flag of the row.
    pub flagged: bool,
}
