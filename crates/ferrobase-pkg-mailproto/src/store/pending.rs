//! The pending rows of after-commit work (rulings 39 and 40 of the plan): a caller of
//! [`crate::store::deliver::store_copy`] adds one row to `_mailproto_after_commit` for each step that must run after the
//! commit, in the same transaction as the copy. A crash after the commit then loses no step: the runner (mail-3) finds
//! the row.

use ferrobase_packages::package_data::DataError;

use crate::ids::RowIds;

/// One static statement on a private table of the package, with its bound values.
#[derive(Debug, Clone, PartialEq)]
pub struct PrivateWrite {
    /// The SQL text: a constant, never built from a value.
    pub sql: &'static str,
    /// The bound values, in the order of the parameters (`?1`, `?2`, ...).
    pub values: Vec<serde_json::Value>,
}

/// The kind of the row of the `mailproto.delivered` registry call (spec 15.3).
pub const KIND_DELIVERED: &str = "delivered";
/// The kind of the row of the push batch (spec 15.3).
pub const KIND_PUSH: &str = "push";

/// The insert of one pending row. A repeat of (kind, message, user) is ignored.
const INSERT_PENDING: &str = "INSERT INTO \"_mailproto_after_commit\" (\"id\", \"kind\", \"message\", \"mailbox\", \"user\", \"created_at\", \
                              \"attempts\", \"next_at\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?6) \
                              ON CONFLICT (\"kind\", \"message\", \"user\") DO NOTHING";

/// One `_mailproto_after_commit` insert: a new id of `ids`, `attempts = 0`, `next_at = created_at = now_ms`. `user`
/// `None` is `''`, so that the unique key (kind, message, user) holds for it too (SQLite treats each NULL as different)
/// and a repeat is ignored by `ON CONFLICT (kind, message, user) DO NOTHING`.
///
/// # Errors
/// The errors of `ids`.
pub fn row(
    ids: &dyn RowIds,
    kind: &'static str,
    message: &str,
    mailbox: &str,
    user: Option<&str>,
    now_ms: i64,
) -> Result<PrivateWrite, DataError> {
    Ok(PrivateWrite {
        sql: INSERT_PENDING,
        values: vec![
            serde_json::Value::String(ids.new_id()?),
            serde_json::Value::String(kind.to_string()),
            serde_json::Value::String(message.to_string()),
            serde_json::Value::String(mailbox.to_string()),
            serde_json::Value::String(user.unwrap_or_default().to_string()),
            serde_json::Value::from(now_ms),
        ],
    })
}
