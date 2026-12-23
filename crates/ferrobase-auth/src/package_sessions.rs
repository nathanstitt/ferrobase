//! A session that the route of a package starts (the package-sessions design): its proof and the rule of its reason.
//! The session has the kind `package`; in `/api/auth` it can only refresh (R3), sign out (R4), read itself (R6) and read
//! its own row (R9).
use crate::{AuthError, AuthResult};

/// What proved the user of a package session at its start. It is also the `method` of the session row (decision D1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// The user redeemed an email-proof code in the same route call.
    Email,
    /// The user is a demo user of the package; no proof.
    Demo,
}

impl Proof {
    /// The text of the proof: `email` or `demo`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Proof::Email => "email",
            Proof::Demo => "demo",
        }
    }
}

/// The most bytes of the reason of a package session.
pub const REASON_BYTES: usize = 200;

/// The rule of the reason of a package session: 1 to [`REASON_BYTES`] bytes, with no control character (Cc, `\n` and
/// `\r` among them), no format character (Cf), and no line or paragraph separator (U+2028, U+2029).
///
/// # Errors
///
/// `invalid_request` (400).
pub fn check_reason(text: &str) -> AuthResult<()> {
    let bad = |c: char| crate::ops::is_control_or_format(c) || matches!(c, '\u{2028}' | '\u{2029}');
    if text.is_empty() || text.len() > REASON_BYTES || text.chars().any(bad) {
        return Err(AuthError::new(
            "invalid_request",
            400,
            format!("a reason is 1 to {REASON_BYTES} bytes, with no control, format or line character"),
        ));
    }
    Ok(())
}
