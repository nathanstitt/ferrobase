//! The text values of the collections of the package (spec 9.1, 9.4): each type has `as_str`, the text in a row, and
//! `parse`, which gives `None` for a text that is not a value of the type.

/// The `direction` of a message (spec 9.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// A received message.
    In,
    /// A sent message.
    Out,
    /// A draft.
    Draft,
}

/// The `verdict` of a message (spec 9.4, 14.1, 23.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// The message goes to the inbox.
    Accept,
    /// The message goes to the junk folder.
    Junk,
    /// The message is refused with a permanent error.
    Reject,
    /// The message is accepted and not stored.
    Discard,
    /// The message is refused with a temporary error.
    Tempfail,
    /// A virus scanner found a virus: the parts are blocked (spec 10.3).
    Virus,
}

/// The `special` value of a folder (spec 9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecialFolder {
    /// The inbox.
    Inbox,
    /// The sent messages.
    Sent,
    /// The drafts.
    Drafts,
    /// The archive.
    Archive,
    /// The junk folder.
    Junk,
    /// The trash.
    Trash,
}

/// The `role` of a member of a mailbox (spec 9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemberRole {
    /// Can change the mailbox and its members.
    Owner,
    /// Can read and send.
    Member,
    /// Can read and change only its own states.
    Reader,
}

/// The text of each value of an enum, in one table, so that `as_str` and `parse` cannot drift.
macro_rules! text_values {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $name {
            /// Each value, in the order of the spec.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The text of the value in a row.
            #[must_use]
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            /// The value of `text`, or `None` when `text` is not a value of the type.
            #[must_use]
            pub fn parse(text: &str) -> Option<$name> {
                match text {
                    $($text => Some($name::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

text_values!(Direction { In => "in", Out => "out", Draft => "draft" });
text_values!(Verdict {
    Accept => "accept",
    Junk => "junk",
    Reject => "reject",
    Discard => "discard",
    Tempfail => "tempfail",
    Virus => "virus",
});
text_values!(SpecialFolder {
    Inbox => "inbox",
    Sent => "sent",
    Drafts => "drafts",
    Archive => "archive",
    Junk => "junk",
    Trash => "trash",
});
text_values!(MemberRole { Owner => "owner", Member => "member", Reader => "reader" });
