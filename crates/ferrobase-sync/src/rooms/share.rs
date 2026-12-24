//! Share credentials (spec 2d section 14.5; plan 2d-3 Task 13, rulings 16 and 17): a `hello` with `share` in place of
//! `token` makes a share connection. It has no user. It opens one document, with the role of its credential, and
//! nothing else: each JSON frame other than `ping` and `token` is refused with `not_allowed` before its own handling
//! (`server.rs`), and a `state_request` of any other document is `closed` `not_allowed`.
//!
//! - The credential holds while its share row exists. The open checks the row in place of the read rule, the access
//!   recheck checks it after each commit that changes the share collection (spec 14.1, ruling 50), and the store checks
//!   it, with the document and the role of the credential, in each append transaction (`BatchSource::Share`).
//! - The hub cannot verify the token itself (`ferrobase-sync` does not depend on `ferrobase-js`, fact Y44): the binary
//!   gives a [`ShareVerifier`] (`Hub::attach_share_verifier`).
use ferrobase_data::{
    CollectionName, Database, RowId,
    yjs::{DocTarget, StoreError},
};

use super::OpenRefusal;
use crate::auth::AuthRefusal;

/// What a verified share credential gives (ruling 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareClaims {
    /// The one document that the credential opens.
    pub document: DocTarget,
    /// True for the edit role; false for the read role.
    pub edit: bool,
    /// The share row (collection, id): the credential holds while it exists.
    pub share: (CollectionName, RowId),
    /// The package that signed the credential.
    pub package: String,
    /// When the credential stops working, in milliseconds since the Unix epoch.
    pub expires_at: i64,
}

impl ShareClaims {
    /// The key of the share in the connection limits (spec 14.5): `share:<share row id>`.
    #[must_use]
    pub fn count_key(&self) -> String {
        format!("share:{}", self.share.1.as_str())
    }

    /// The principal of an awareness client id (ruling 52): the share row, never the token. Two connections of one
    /// share row are one principal.
    #[must_use]
    pub fn principal(&self) -> String {
        format!("share:{}/{}", self.share.0, self.share.1.as_str())
    }
}

/// Verifies the text of a `hello` `share` field (ruling 17). The binary implements it over the package's token key
/// (purpose `yjs.share`).
pub trait ShareVerifier: Send + Sync {
    /// The claims of `token`.
    ///
    /// # Errors
    ///
    /// [`AuthRefusal::InvalidToken`] for each failure but the expiry (one fixed refusal: the reason does not go to the
    /// client); [`AuthRefusal::TokenExpired`] after its end; [`AuthRefusal::Busy`] when the key cannot be read now.
    fn verify(&self, token: &str) -> Result<ShareClaims, AuthRefusal>;
}

/// The read right and the edit right of a share connection with `claims` on the document of `target` (spec 14.5): none
/// for another document; else both rights of the credential's role while the share row exists, read with full
/// authority in place of the read rule.
pub(crate) fn share_rights(database: &Database, claims: &ShareClaims, target: &DocTarget) -> Result<(bool, bool), OpenRefusal> {
    if claims.document != *target {
        return Ok((false, false));
    }
    match database.yjs_share_exists(&claims.share.0, &claims.share.1) {
        Ok(true) => Ok((true, claims.edit)),
        Ok(false) => Ok((false, false)),
        Err(StoreError::Busy) => Err(OpenRefusal::ServerBusy),
        Err(_) => Err(OpenRefusal::Storage),
    }
}
