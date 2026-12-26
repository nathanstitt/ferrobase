//! The parts that the file methods share (spec 13.2, 13.3, 16.4): the rows of a folder with the names that a client sees
//! (plan ruling 15), the data handle of the signed-in user, the row version, the ETag of a stored file, the id of a new
//! row, and the refusals of a write.

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::files::FileRecord;
use ferrobase_data::names::new_ulid;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, PackageData};

use crate::auth::server_error;
use crate::error::{DavError, Precondition};
use crate::mapping::FileEntry;
use crate::resolve::{read_error, shown_rows, text_of};
use crate::state::DavState;

/// A row of a file entry with the name that its folder shows for it (plan ruling 15).
#[derive(Debug, Clone, PartialEq)]
pub struct FileRow {
    /// The row as the user reads it.
    pub row: Row,
    /// The name that a client sees: the real name, or the shown name of a second row of one name.
    pub shown: String,
    /// The `_version` of the row.
    pub version: i64,
    /// The stored file of a file row; `None` for a folder and for a row with no file.
    pub record: Option<FileRecord>,
}

/// The name that a folder shows for the row `id` whose real name is `name`, when it is the row of rank `rank` of that
/// name in id order (plan ruling 15): rank 0 keeps the name; each later rank is `<stem> (<last 6 of id>).<ext>`.
#[must_use]
pub fn shown_name(name: &str, id: &str, rank: usize) -> String {
    if rank == 0 { name.to_string() } else { crate::resolve::shown_name(name, id) }
}

/// The rows that `user` sees in the folder `parent` of `entry` (`None`: the root folder of the entry), in id order, each
/// with its shown name, its version and its stored file; at most `maxTreeItems` rows.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn children(state: &DavState, user: &VerifiedUser, entry: &FileEntry, parent: Option<&str>) -> Result<Vec<FileRow>, DavError> {
    let rows = shown_rows(state, user, entry, parent).await?;
    Ok(rows.into_iter().map(|(shown, row, record)| FileRow { version: version_of(&row).unwrap_or(0), row, shown, record }).collect())
}

/// The data handle of the signed-in user; 500 when the binary gave no data parts.
pub(crate) fn user_data(state: &DavState, user: &VerifiedUser) -> Result<PackageData, DavError> {
    state.cx.as_user(user.user()).ok_or_else(|| {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        server_error()
    })
}

/// The `_version` of a row that a read gave.
pub(crate) fn version_of(row: &Row) -> Option<i64> {
    match row.get("_version") {
        Some(Value::Int(version)) => Some(*version),
        _ => None,
    }
}

/// The ETag of a stored file (spec 16.4 and the ETag ruling of Task 10): the quoted first 32 hex characters (128 bits)
/// of the SHA-256 of its blob. The full hash made an `If` header too long for a reference client (litmus has a buffer
/// of 200 bytes). GET, HEAD, PUT, `getetag`, `If-Match` and the `If` header all use this one form.
pub(crate) fn etag_of(record: &FileRecord) -> String {
    format!("\"{}\"", record.hash.get(..32).unwrap_or(&record.hash))
}

/// The id of a row of `row`; 500 for a row with no id (a read always gives it).
pub(crate) fn id_of(row: &Row) -> Result<String, DavError> {
    text_of(row, "id").map(str::to_string).ok_or_else(server_error)
}

/// The key of a row in `_dav_props` (spec 13.5): `<entry>:<row id>`.
pub(crate) fn props_key(entry: &FileEntry, id: &str) -> String {
    format!("{}:{id}", entry.name)
}

/// A new ULID for a row that `dav` makes. With no random bytes from the system, no id is made: 500.
pub(crate) fn new_row_id(state: &DavState) -> Result<String, DavError> {
    let mut random = [0_u8; 10];
    getrandom::fill(&mut random).map_err(|_| {
        tracing::error!(event = "dav_random_failed", "the system gave no random bytes for a row id");
        server_error()
    })?;
    Ok(new_ulid(u64::try_from(state.clock.now_ms()).unwrap_or(0), random))
}

/// 403 `need-privileges`: a rule or a hook of the app refused the write (spec 20.1).
pub(crate) fn need_privileges() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::dav("need-privileges")), code: "rule_denied" }
}

/// 409 `dav_name_shown`: a write to a name that the server made for a second row of one name (plan ruling 15).
pub(crate) fn name_shown() -> DavError {
    DavError::Status { status: 409, precondition: None, code: "dav_name_shown" }
}

/// A plain refusal with `status` and `code`.
pub(crate) fn refusal(status: u16, code: &'static str) -> DavError {
    DavError::Status { status, precondition: None, code }
}

/// The seconds of `Retry-After` of a write whose guarded rows changed in each attempt of the server.
const WRITE_CONFLICT_RETRY_AFTER: u64 = 1;

/// The refusal of a write of a data handle that is not `Stale` (the caller judges a stale row itself).
pub(crate) fn write_refusal(error: &DataError) -> DavError {
    match error {
        // The write guard of cards (plan dav-4, Task 3c) refused a group member that the check of the DAV write passed
        // (a member changed between the two), or a card text that does not parse (a COPY or MOVE of such a stored text
        // of a group): the answer of the DAV check, with the same code.
        DataError::Hook { code, .. } if code == crate::carddav::home::GROUP_MEMBER_INVALID => crate::carddav::home::group_member_invalid(),
        DataError::Hook { code, .. } if code == crate::carddav::scan::VCARD_INVALID => crate::carddav::scan::invalid_card(),
        DataError::Rule | DataError::Hook { .. } => need_privileges(),
        DataError::Conflict | DataError::Stale => refusal(409, "conflict"),
        DataError::Validation { .. } => refusal(400, "invalid_row"),
        DataError::RowTooLarge { .. } => refusal(413, "row_too_large"),
        DataError::NotFound => refusal(404, "not_found"),
        // A row that a guard read changed in each attempt of the server (`write_conflict`, plan dav-4, Task 3e): nothing
        // was written. 503 with `Retry-After`, because a DAV client sends a 503 again and takes a 409 of a PUT as final.
        DataError::WriteConflict => DavError::Busy { retry_after: WRITE_CONFLICT_RETRY_AFTER },
        error => read_error(error),
    }
}

/// The answer of a check of a data handle (`can_create`, `can_update`, `can_delete`): `false` for a row that is gone.
pub(crate) fn allowed(checked: Result<bool, DataError>) -> Result<bool, DavError> {
    match checked {
        Ok(allowed) => Ok(allowed),
        Err(DataError::NotFound) => Ok(false),
        Err(error) => Err(read_error(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plan dav-4, Task 3e (condition c): a write whose guarded row changed in each attempt of the server
    /// (`write_conflict`) is 503 with `Retry-After: 1`: a DAV client sends a 503 again, and takes a 409 of a PUT as final.
    /// The twin: `conflict` stays 409 with no `Retry-After`.
    #[test]
    fn a_write_conflict_is_503_with_retry_after_1() {
        let response = write_refusal(&DataError::WriteConflict).into_response();
        assert_eq!(response.status(), 503);
        let retry = response.headers().get(axum::http::header::RETRY_AFTER).and_then(|value| value.to_str().ok());
        assert_eq!(retry, Some("1"));
        let twin = write_refusal(&DataError::Conflict).into_response();
        assert_eq!(twin.status(), 409);
        assert_eq!(twin.headers().get(axum::http::header::RETRY_AFTER), None);
    }
}
