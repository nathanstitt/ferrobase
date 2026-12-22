//! The six special folders of a user in a mailbox (ruling 7 of the plan).
//!
//! Only the server writes a special folder (the field rule of `special`), so the caller gives a `system()` handle. Two
//! callers can make the folders of one (user, mailbox) at one time: the unique index (`user`, `mailbox`, `special`) lets
//! one set in, and the other caller reads that set.

use std::collections::BTreeMap;

use ferrobase_data::{Expr, Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp, PackageData};

use crate::ids::RowIds;
use crate::model::SpecialFolder;
use crate::rows::{FOLDERS, eq, field, find_all, text};

/// The ids of the six special folders of a user in a mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialIds {
    /// The inbox.
    pub inbox: String,
    /// The sent messages.
    pub sent: String,
    /// The drafts.
    pub drafts: String,
    /// The archive.
    pub archive: String,
    /// The junk folder.
    pub junk: String,
    /// The trash.
    pub trash: String,
}

/// The most names that one special tries when a folder of the user holds its name: `Junk`, then `Junk 2` to `Junk 8`.
const NAME_TRIES: usize = 8;

/// The name of a new special folder.
pub(crate) fn name_of(special: SpecialFolder) -> &'static str {
    match special {
        SpecialFolder::Inbox => "Inbox",
        SpecialFolder::Sent => "Sent",
        SpecialFolder::Drafts => "Drafts",
        SpecialFolder::Archive => "Archive",
        SpecialFolder::Junk => "Junk",
        SpecialFolder::Trash => "Trash",
    }
}

/// The special folders of `user` in `mailbox` that exist, by special.
type Found = BTreeMap<&'static str, String>;

/// The special folders of `user` in `mailbox` that exist.
fn read_special(data: &PackageData, user: &str, mailbox: &str) -> Result<Found, DataError> {
    let filter = Expr::And(vec![eq("user", user), eq("mailbox", mailbox), Expr::Not(Box::new(Expr::IsNull(field("special"))))]);
    let mut found = Found::new();
    for row in find_all(data, FOLDERS, filter)? {
        if let (Some(special), Some(id)) = (text(&row, "special").and_then(SpecialFolder::parse), text(&row, "id")) {
            found.insert(special.as_str(), id.to_string());
        }
    }
    Ok(found)
}

/// The six ids, when `found` has each.
fn complete(found: &Found) -> Option<SpecialIds> {
    let id = |special: SpecialFolder| found.get(special.as_str()).cloned();
    Some(SpecialIds {
        inbox: id(SpecialFolder::Inbox)?,
        sent: id(SpecialFolder::Sent)?,
        drafts: id(SpecialFolder::Drafts)?,
        archive: id(SpecialFolder::Archive)?,
        junk: id(SpecialFolder::Junk)?,
        trash: id(SpecialFolder::Trash)?,
    })
}

/// The insert of the special folder `special` with the name `name`, with an id of `ids`.
fn insert(ids: &dyn RowIds, user: &str, mailbox: &str, special: SpecialFolder, name: &str) -> Result<DataOp, DataError> {
    Ok(DataOp::Insert { collection: FOLDERS.to_string(), row: special_folder_row(&ids.new_id()?, user, mailbox, special, name) })
}

/// The row `id` of the special folder `special` of `user` in `mailbox`, with the name `name`. The seed makes it too.
pub(crate) fn special_folder_row(id: &str, user: &str, mailbox: &str, special: SpecialFolder, name: &str) -> Row {
    [
        ("id", Value::Text(id.to_string())),
        ("user", Value::Text(user.to_string())),
        ("mailbox", Value::Text(mailbox.to_string())),
        ("name", Value::Text(name.to_string())),
        ("special", Value::Text(special.as_str().to_string())),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// The specials of `found` that are missing.
fn missing(found: &Found) -> Vec<SpecialFolder> {
    SpecialFolder::ALL.iter().copied().filter(|special| !found.contains_key(special.as_str())).collect()
}

/// A write that a unique index refused is not an error here: another caller made the folder, or a folder of the user holds
/// the name. The caller reads again.
fn conflict_is_fine(written: Result<Vec<Row>, DataError>) -> Result<(), DataError> {
    match written {
        Ok(_) | Err(DataError::Conflict) => Ok(()),
        Err(error) => Err(error),
    }
}

/// The six special folders of `user` in `mailbox`; it makes the ones that do not exist. Two calls give the same ids, also
/// at one time: the loser of a race reads the winner's rows. A new row gets its id from `ids`: [`crate::ids::ClockIds`]
/// of the package clock, or the `SeedContext` in a seed run. Blocking.
///
/// # Errors
/// The read and write errors of `data`, the errors of `ids`; `Conflict` when a special cannot get a free name.
pub fn ensure_special(data: &PackageData, ids: &dyn RowIds, user: &str, mailbox: &str) -> Result<SpecialIds, DataError> {
    let found = read_special(data, user, mailbox)?;
    make_missing(data, ids, user, mailbox, &found)
}

/// [`ensure_special`] as the loser of a race runs it (feature `test-support`): its first read saw no folder, and another
/// caller wrote the folders after that read.
///
/// # Errors
/// As [`ensure_special`].
#[cfg(feature = "test-support")]
pub fn ensure_special_after_stale_read(data: &PackageData, ids: &dyn RowIds, user: &str, mailbox: &str) -> Result<SpecialIds, DataError> {
    make_missing(data, ids, user, mailbox, &Found::new())
}

/// Makes the specials that `found` does not have: all in one batch first; after a refusal, the rows that exist are read
/// again, and each special that is still missing gets the first free name.
fn make_missing(data: &PackageData, ids: &dyn RowIds, user: &str, mailbox: &str, found: &Found) -> Result<SpecialIds, DataError> {
    if let Some(done) = complete(found) {
        return Ok(done);
    }
    let insert = |special: SpecialFolder, name: &str| insert(ids, user, mailbox, special, name);
    let ops = missing(found).into_iter().map(|special| insert(special, name_of(special))).collect::<Result<_, _>>()?;
    conflict_is_fine(data.batch(ops))?;
    let mut found = read_special(data, user, mailbox)?;
    for special in missing(&found) {
        for name in (1..=NAME_TRIES).map(|try_number| numbered(name_of(special), try_number)) {
            conflict_is_fine(data.batch(vec![insert(special, &name)?]))?;
            found = read_special(data, user, mailbox)?;
            if found.contains_key(special.as_str()) {
                break;
            }
        }
    }
    complete(&found).ok_or(DataError::Conflict)
}

/// The name of try `try_number`: the name itself, then the name with the number.
fn numbered(name: &str, try_number: usize) -> String {
    if try_number == 1 { name.to_string() } else { format!("{name} {try_number}") }
}
