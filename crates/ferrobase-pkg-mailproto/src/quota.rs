//! The quota of a mailbox (spec 10.7).

use ferrobase_packages::package_data::{DataError, PackageData};

use crate::rows::{MAILBOXES, int};
use crate::settings::MailSettings;

/// The bytes of one MiB.
const MIB: u64 = 1024 * 1024;

/// The quota of a mailbox in bytes; `None` for no quota. `quota_bytes` NULL is `defaultQuotaMb`, and 0 (as a value of
/// either) is no quota. A negative `quota_bytes` is not a quota that an admin can mean: it is read as NULL.
#[must_use]
pub fn quota_of(settings: &MailSettings, quota_bytes: Option<i64>) -> Option<u64> {
    let bytes = match quota_bytes.and_then(|bytes| u64::try_from(bytes).ok()) {
        Some(bytes) => bytes,
        None => settings.default_quota_mb.saturating_mul(MIB),
    };
    (bytes > 0).then_some(bytes)
}

/// The room of a mailbox for a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaRoom {
    /// The message fits.
    Fits,
    /// The mailbox is at or above its quota.
    Full,
    /// The mailbox is below its quota, and the message puts it above.
    OverAfter,
}

/// The room of `mailbox` for `add` more bytes (spec 10.7): `Full` when `used_bytes` is at or above the quota, `OverAfter`
/// when `used_bytes + add` is above it, else `Fits`. A mailbox with no quota always `Fits`. Blocking.
///
/// # Errors
/// The read errors of `data`; `NotFound` when the mailbox does not exist.
pub fn room(data: &PackageData, settings: &MailSettings, mailbox: &str, add: u64) -> Result<QuotaRoom, DataError> {
    let row = data.get(MAILBOXES, mailbox)?.ok_or(DataError::NotFound)?;
    let Some(quota) = quota_of(settings, int(&row, "quota_bytes")) else { return Ok(QuotaRoom::Fits) };
    // A negative count is a drift (ruling 6 of the spec): it is read as 0, and the repair job counts it again.
    let used = int(&row, "used_bytes").and_then(|used| u64::try_from(used).ok()).unwrap_or(0);
    Ok(if used >= quota {
        QuotaRoom::Full
    } else if used.saturating_add(add) > quota {
        QuotaRoom::OverAfter
    } else {
        QuotaRoom::Fits
    })
}
