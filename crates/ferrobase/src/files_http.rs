//! The files of the HTTP layer (part 1e-2). This part holds the MAC key of file URLs.
use std::sync::{Arc, Weak};

use ferrobase_auth::secrets::MacLabel;
use ferrobase_auth::service::Auth;
use ferrobase_data::DbError;
use ferrobase_data::files::FileUrlKey;

/// The key of signed file URLs (plan 1e-2, ruling 17) from the master key of 1c: the sub-key `FileUrl`. The master key
/// is read at each use, so a rotation applies at once: each signed URL of before it is invalid.
///
/// The key holds the service weakly, so the files service does not keep it alive after its stop. A use when the
/// service is gone is refused with `server_busy`. The key and the MACs are never in a log or a message.
pub struct MasterFileKey(Weak<Auth>);

impl MasterFileKey {
    /// The key of the auth service `auth`.
    #[must_use]
    pub fn of(auth: &Arc<Auth>) -> MasterFileKey {
        MasterFileKey(Arc::downgrade(auth))
    }
}

impl FileUrlKey for MasterFileKey {
    fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        let auth = self.0.upgrade().ok_or_else(|| DbError {
            code: "server_busy",
            message: "the server is stopping".to_string(),
            field: None,
            reason: None,
        })?;
        let master = auth.master();
        Ok(master.mac_key(MacLabel::FileUrl).mac(parts))
    }
}
