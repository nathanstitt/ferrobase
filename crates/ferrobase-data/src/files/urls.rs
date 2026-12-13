//! Signed URLs of files (part 1e-2, Task 6; spec 6.3, plan ruling 17).
//!
//! A signed URL is `<origin>/api/files/<id>?exp=<ms>&sig=<mac>`. The MAC is the HMAC of the sub-key of file URLs over
//! `[id, exp text]`. The check reads no table: a forged URL costs no read.
use data_encoding::BASE64URL_NOPAD;

use crate::files::Files;
use crate::names::is_ulid;
use crate::route_codes::mac_eq;
use crate::session::DbError;

/// Why a signed URL is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlRefusal {
    /// The end of the URL is not after the clock.
    Expired,
    /// The URL is altered or was never signed by this server.
    Invalid,
}

fn refused(message: &str) -> DbError {
    DbError { code: "invalid_row", message: message.to_string(), field: None, reason: None }
}

impl Files {
    /// The URL of the file: `<origin>/api/files/<id>`, with `?exp=<ms>&sig=<mac>` when `expires_at` is given.
    ///
    /// # Errors
    /// `id` is not a file id, `expires_at` is negative, or the key of file URLs is not available.
    pub fn url(&self, id: &str, expires_at: Option<i64>) -> Result<String, DbError> {
        // An id that is not a ULID would put text of the caller in the path and under a MAC.
        if !is_ulid(id) {
            return Err(refused("the id of a file is a ULID"));
        }
        let base = format!("{}/api/files/{id}", self.origin());
        let Some(end) = expires_at else {
            return Ok(base);
        };
        if end < 0 {
            return Err(refused("the end of a signed URL has no sign"));
        }
        let exp = end.to_string();
        let mac = self.url_key().file_url_mac(&[id.as_bytes(), exp.as_bytes()])?;
        Ok(format!("{base}?exp={exp}&sig={}", BASE64URL_NOPAD.encode(&mac)))
    }

    /// Checks a signed URL; gives its end. The MAC first; then the end against the clock. No read of the database.
    ///
    /// The `exp` text must be the canonical decimal of its value, so one end has one text and only that text is signed.
    ///
    /// # Errors
    /// [`UrlRefusal::Invalid`] for each fault of the id, the end text, the signature or the MAC (also when the key is
    /// not available: a key fault while the server stops gives `Invalid`, as plan ruling 17 says for each other fault);
    /// [`UrlRefusal::Expired`] when the end is not after the clock.
    pub fn check_signature(&self, id: &str, exp: &str, sig: &str) -> Result<i64, UrlRefusal> {
        if !is_ulid(id) {
            return Err(UrlRefusal::Invalid);
        }
        let end: i64 = exp.parse().map_err(|_| UrlRefusal::Invalid)?;
        if end < 0 || end.to_string() != exp {
            return Err(UrlRefusal::Invalid);
        }
        let given = BASE64URL_NOPAD.decode(sig.as_bytes()).map_err(|_| UrlRefusal::Invalid)?;
        if given.len() != 32 {
            return Err(UrlRefusal::Invalid);
        }
        let expected = self.url_key().file_url_mac(&[id.as_bytes(), exp.as_bytes()]).map_err(|_| UrlRefusal::Invalid)?;
        if !mac_eq(&given, &expected) {
            return Err(UrlRefusal::Invalid);
        }
        if end <= self.now_ms() {
            return Err(UrlRefusal::Expired);
        }
        Ok(end)
    }
}
