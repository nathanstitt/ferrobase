//! The Sent copy of a submission and a client that appends it again (spec 17, ruling 23 of the spec).

use ferrobase_data::Expr;
use ferrobase_packages::package_data::{DataError, PackageData};

use crate::model::Direction;
use crate::rows::{MESSAGES, eq, text};
use crate::store::deliver::{at_least, newest_first};

/// The time in which an APPEND of the same message is the Sent copy that exists: 10 minutes.
pub const SENT_WINDOW_MS: i64 = 10 * 60 * 1000;

/// Blocking. The id of the newest Sent copy (`direction = out`) of `user` in `mailbox` with the `Message-ID`
/// `message_id` and a `received_at` of at most [`SENT_WINDOW_MS`] before `now_ms`; `None` when no such copy exists.
///
/// # Errors
/// The read errors of `data`.
pub fn recent_sent_copy(data: &PackageData, user: &str, mailbox: &str, message_id: &str, now_ms: i64) -> Result<Option<String>, DataError> {
    let filter = Expr::And(vec![
        eq("mailbox", mailbox),
        eq("message_id", message_id),
        eq("direction", Direction::Out.as_str()),
        eq("sent_by", user),
        at_least("received_at", now_ms.saturating_sub(SENT_WINDOW_MS)),
    ]);
    let rows = data.find(MESSAGES, Some(&filter), &newest_first("received_at"), Some(1))?;
    Ok(rows.first().and_then(|row| text(row, "id")).map(str::to_string))
}
