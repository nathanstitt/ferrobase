//! The refusal of a mail connection (ruling 20, checklist 35): one fixed line, then the close. The same bytes for each
//! cause (no org, an unknown, suspended, hidden or archived org, an org that cannot open, no shard), as the one 404 of
//! the web front: a client learns no reason.

/// The refusal of a listener whose name ends with `imap` or `imaps`.
pub const IMAP_REFUSAL: &[u8] = b"* BYE [UNAVAILABLE] Service not available\r\n";

/// The refusal of each other listener (SMTP).
pub const SMTP_REFUSAL: &[u8] = b"421 4.3.2 Service not available\r\n";

/// The refusal line of the listener `listener` (`<package>.<listener>`).
#[must_use]
pub fn refuse_line(listener: &str) -> &'static [u8] {
    if listener.ends_with("imap") || listener.ends_with("imaps") { IMAP_REFUSAL } else { SMTP_REFUSAL }
}
