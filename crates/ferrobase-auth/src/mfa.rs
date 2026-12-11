//! The step after a first factor (spec 19; decision P12). This module is the only place that builds
//! [`Grant::FirstFactorDone`]. Task 25 adds the pending step and the policy: then a user with a second factor, or with
//! "require MFA" on, gets a pending step here and no session.
use ferrobase_data::UserId;
use ferrobase_sync::auth::SessionKind;

use crate::{
    AuthResult,
    service::{Auth, Request, SignedIn},
    sessions::{Grant, NewSession},
};

/// The result of a correct first factor of `user` with `method`: a session (no second factor exists before Task 24).
///
/// # Errors
///
/// The errors of [`Auth::start_session`].
pub(crate) fn after_first_factor(auth: &Auth, user: &UserId, method: &str, request: &Request<'_>) -> AuthResult<SignedIn> {
    auth.start_session(Grant::FirstFactorDone, NewSession { user, kind: SessionKind::User, method, mfa: false, request, actor: None })
        .map(SignedIn::Session)
}
