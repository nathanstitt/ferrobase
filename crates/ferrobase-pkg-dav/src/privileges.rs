//! The privileges of the signed-in user on a resource (spec 12). Each one is a dry run of a rule through the `can_*` checks
//! of the act-as-user handle: `dav` repeats no rule. A check that the handle cannot run is a refusal of the request, not a
//! privilege.

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::PackageData;

use crate::auth::server_error;
use crate::error::DavError;
use crate::files::allowed;
use crate::mapping::FileEntry;
use crate::object::ObjectEntry;
use crate::resolve::{Resource, blocking, text_of};
use crate::state::DavState;

/// The privileges of `current-user-privilege-set` (RFC 3744). `dav` gives no `DAV:acl`: a client cannot change the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Privileges {
    /// `DAV:read`.
    pub read: bool,
    /// `DAV:write-content`.
    pub write_content: bool,
    /// `DAV:bind`: a new member in the collection.
    pub bind: bool,
    /// `DAV:unbind`: a member removed from the collection.
    pub unbind: bool,
    /// `DAV:write-properties`.
    pub write_properties: bool,
}

impl Privileges {
    /// Read and nothing more: a resource that has no row (the context root, the principal, a home).
    #[must_use]
    pub fn read_only() -> Privileges {
        Privileges { read: true, ..Privileges::default() }
    }

    /// The local names of the privileges that hold, in the order of RFC 3744. `read-current-user-privilege-set` holds
    /// with `read` (spec 12): a user who reads a resource reads this set.
    #[must_use]
    pub fn names(&self) -> Vec<&'static str> {
        [
            (self.read, "read"),
            (self.read, "read-current-user-privilege-set"),
            (self.write_content, "write-content"),
            (self.bind, "bind"),
            (self.unbind, "unbind"),
            (self.write_properties, "write-properties"),
        ]
        .into_iter()
        .filter_map(|(holds, name)| holds.then_some(name))
        .collect()
    }
}

/// The row of a new file in the folder `parent` (`None`: a root row) that the user would make: the dry run of `bind`.
fn new_child(entry: &FileEntry, parent: Option<&str>, user: &str) -> Row {
    let parent = parent.map_or(Value::Null, |id| Value::Text(id.to_string()));
    Row::from([
        (entry.parent.clone(), parent),
        (entry.owner.clone(), Value::Text(user.to_string())),
        (entry.name_field.clone(), Value::Text("x".to_string())),
        (entry.folder.clone(), Value::Bool(false)),
    ])
}

/// The set of one column of `row` with its stored value: the dry run of an update of that column.
fn same(row: &Row, column: &str) -> Row {
    Row::from([(column.to_string(), row.get(column).cloned().unwrap_or(Value::Null))])
}

/// The checks of a resource of a file entry, as the user of `data`.
fn of_files(data: &PackageData, user: &str, resource: &Resource) -> Result<Privileges, DavError> {
    match resource {
        Resource::FileEntryRoot(entry) => {
            // The root folder of an entry has no row: a member of it is a root row of the user, which the user made, so
            // the create rule of a root row answers both bind and unbind.
            let bind = allowed(data.can_create(&entry.items, &new_child(entry, None, user)))?;
            Ok(Privileges { read: true, bind, unbind: bind, ..Privileges::default() })
        }
        Resource::Folder(entry, row) => {
            let Some(id) = text_of(row, "id") else { return Err(server_error()) };
            let read = allowed(data.can_read(&entry.items, id))?;
            let bind = allowed(data.can_create(&entry.items, &new_child(entry, Some(id), user)))?;
            // A delete rule is judged on a stored row, and a folder can be empty: the folder row is the row of the check.
            // For a rule that gives the folder and its members the same delete right (the drive rules: the owner, or a
            // `writer` share of the row or of its parent) the answer is the same; a write still runs the rule of the
            // member itself.
            let unbind = allowed(data.can_delete(&entry.items, id))?;
            let write_properties = allowed(data.can_update(&entry.items, id, &same(row, &entry.name_field)))?;
            // The content of a folder is its members.
            Ok(Privileges { read, write_content: bind, bind, unbind, write_properties })
        }
        Resource::File(entry, row, _) => {
            let Some(id) = text_of(row, "id") else { return Err(server_error()) };
            let read = allowed(data.can_read(&entry.items, id))?;
            let write_content = allowed(data.can_update(&entry.items, id, &same(row, &entry.file)))?;
            let write_properties = allowed(data.can_update(&entry.items, id, &same(row, &entry.name_field)))?;
            // A file is a member of its folder: bind is a new member beside it, unbind is the delete of the file.
            let bind = allowed(data.can_create(&entry.items, &new_child(entry, text_of(row, &entry.parent), user)))?;
            let unbind = allowed(data.can_delete(&entry.items, id))?;
            Ok(Privileges { read, write_content, bind, unbind, write_properties })
        }
        _ => Ok(Privileges::read_only()),
    }
}

/// The parent of an object for [`of_object`]: the collection and the id of its calendar or address book, and whether the
/// probe of dav-3 ruling 10 made it read only.
struct ObjectParent<'a> {
    collection: &'a str,
    id: &'a str,
    read_only: bool,
}

/// The privileges of an object `row` (a calendar object or a card) of `objects` in `parent`, as the user of `data` at the
/// time `now_ms`: the read of its parent, and the write rules of its own row (final review B, minor 5).
///
/// - `unbind` runs the rule as DELETE does: the update of `deletedAt` to `now_ms` and `href` to null for a soft delete,
///   else the delete.
/// - `write-content` runs the update rule with the columns that each PUT of the row writes and that do not depend on the
///   new text: the calendar and the href that the PUT writes. The new raw text, its mark and the index columns are
///   not known before the PUT, so the probe does not set them: the rule sees their stored values there. A rule that
///   reads one of them can refuse the PUT of a text that the probe passed; the PUT then runs the rule again (403).
///
/// A read-only parent gives no write. An object has no members and no properties of its own: no `bind`, and
/// `write-properties` is `write-content`.
fn of_object(data: &PackageData, parent: &ObjectParent<'_>, entry: &ObjectEntry, row: &Row, now_ms: i64) -> Result<Privileges, DavError> {
    let read = allowed(data.can_read(parent.collection, parent.id))?;
    let Some(id) = text_of(row, "id") else { return Err(server_error()) };
    if parent.read_only {
        return Ok(Privileges { read, ..Privileges::default() });
    }
    let objects = &entry.map;
    // The href that a PUT at the path of the row writes: the stored one, or `<row id>.<extension>` for a row with none.
    let href = entry.name_of(row);
    let written = Row::from([(objects.parent.clone(), Value::Text(parent.id.to_string())), (objects.href.clone(), Value::Text(href))]);
    let write_content = allowed(data.can_update(&objects.collection, id, &written))?;
    let unbind = match &objects.deleted_at {
        Some(column) => {
            let removed = Row::from([(column.clone(), Value::Int(now_ms)), (objects.href.clone(), Value::Null)]);
            allowed(data.can_update(&objects.collection, id, &removed))?
        }
        None => allowed(data.can_delete(&objects.collection, id))?,
    };
    Ok(Privileges { read, write_content, bind: false, unbind, write_properties: write_content })
}

/// The privileges of `user` on `resource`, from the `can_*` checks of the act-as-user handle (spec 12). A calendar has the
/// privileges of `caldav::props::privileges_of_calendar` (ruling 10) and an address book those of
/// `carddav::props::privileges_of_book`; a calendar object and a card have the write rules of their own row (the LOCK of
/// an object needs one, as its PUT and DELETE do; FR-2). A resource that has no row (the context root, the
/// principal, a home, the inbox and the outbox) is read only.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn privileges_of(state: &DavState, user: &VerifiedUser, resource: &Resource) -> Result<Privileges, DavError> {
    if let Resource::Calendar(calendar) = resource {
        let data = crate::caldav::home::data_of(state, user)?;
        let calendar = calendar.as_ref().clone();
        return blocking(move || crate::caldav::props::privileges_of_calendar(&data, &calendar)).await;
    }
    if let Resource::CalObject(calendar, row) = resource {
        let data = crate::caldav::home::data_of(state, user)?;
        let (calendar, row, now_ms) = (calendar.as_ref().clone(), row.clone(), state.clock.now_ms());
        return blocking(move || {
            let parent =
                ObjectParent { collection: &calendar.entry.parent.collection, id: &calendar.parent_id, read_only: calendar.read_only };
            of_object(&data, &parent, &ObjectEntry::of_calendar(&calendar.entry), &row, now_ms)
        })
        .await;
    }
    if let Resource::Book(book) = resource {
        let data = crate::caldav::home::data_of(state, user)?;
        let book = book.as_ref().clone();
        return blocking(move || crate::carddav::props::privileges_of_book(&data, &book)).await;
    }
    if let Resource::Card(book, row) = resource {
        let data = crate::caldav::home::data_of(state, user)?;
        let (book, row, now_ms) = (book.as_ref().clone(), row.clone(), state.clock.now_ms());
        return blocking(move || {
            let parent = ObjectParent { collection: &book.entry.parent.collection, id: &book.parent_id, read_only: book.read_only };
            of_object(&data, &parent, &ObjectEntry::of_book(&book.entry), &row, now_ms)
        })
        .await;
    }
    if !matches!(resource, Resource::FileEntryRoot(_) | Resource::Folder(..) | Resource::File(..)) {
        return Ok(Privileges::read_only());
    }
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let (id, resource) = (user.id.as_str().to_string(), resource.clone());
    blocking(move || of_files(&data, &id, &resource)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_follow_rfc_3744_order() {
        let all = Privileges { read: true, write_content: true, bind: true, unbind: true, write_properties: true };
        assert_eq!(all.names(), ["read", "read-current-user-privilege-set", "write-content", "bind", "unbind", "write-properties"]);
        assert_eq!(Privileges::read_only().names(), ["read", "read-current-user-privilege-set"]);
        assert!(Privileges::default().names().is_empty());
    }
}
