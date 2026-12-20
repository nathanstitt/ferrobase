//! The resolver: a parsed path to a resource, read as the signed-in user (spec 12). Each read is a call of the act-as-user
//! handle in `spawn_blocking`, so a row that the read rule hides is missing, the same as a row that does not exist. A row
//! with its soft-delete column set is missing too (spec ruling 17).

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::files::FileRecord;
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataError, PackageData, PackageFiles};

use crate::auth::server_error;
use crate::error::DavError;
use crate::mapping::{FileEntry, Mapping};
use crate::path::DavPath;
use crate::state::DavState;

/// The user of a principal: the values of the `users` row that the user reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserView {
    /// The id.
    pub id: String,
    /// The name; empty when the row has none.
    pub name: String,
    /// The email; empty when the row has none.
    pub email: String,
}

/// A resource of the DAV tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Resource {
    /// `/dav/`.
    Context,
    /// The principal of the signed-in user.
    Principal(UserView),
    /// The calendar home: empty until dav-3 serves the calendars.
    CalHome,
    /// The address-book home: empty until dav-4 serves the address books.
    CardHome,
    /// The file home: one folder for each file entry.
    FileHome,
    /// The root folder of a file entry: the user's roots and shared roots.
    FileEntryRoot(FileEntry),
    /// A folder row.
    Folder(FileEntry, Row),
    /// A file row and its stored file; `None` for a row with no file (an empty row that a lock made). The record is boxed:
    /// it is the largest part of a resource.
    File(FileEntry, Row, Option<Box<FileRecord>>),
    /// No resource at the path. `parent` is the folder where it would be made, when that folder exists.
    Missing {
        /// The resource of the parent path, when it is a folder that exists.
        parent: Option<Box<Resource>>,
    },
}

/// A 404 with no detail.
pub(crate) fn not_found() -> DavError {
    DavError::Status { status: 404, precondition: None, code: "not_found" }
}

/// The refusal of a read of a data handle: 503 for a stopped read, else 500.
fn read_error(error: &DataError) -> DavError {
    if matches!(error, DataError::Busy) {
        return DavError::Busy { retry_after: 1 };
    }
    tracing::error!(event = "dav_read_failed", code = error.code(), "a read of the DAV resolver failed");
    server_error()
}

/// The resource of `path` for `user`, with the entries of `mapping`: the mapping that the request parsed its path with,
/// so one request sees one generation. A path with another user's id is 404 (spec ruling 12), and so is the name of an
/// entry that the mapping does not have.
///
/// # Errors
/// 404 as above; 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn resolve(state: &DavState, user: &VerifiedUser, mapping: &Mapping, path: &DavPath) -> Result<Resource, DavError> {
    let own = user.id.as_str();
    let of_user = match path {
        DavPath::Context => return Ok(Resource::Context),
        DavPath::Principal { user }
        | DavPath::CalHome { user }
        | DavPath::CardHome { user }
        | DavPath::FileHome { user }
        | DavPath::Calendar { user, .. }
        | DavPath::CalObject { user, .. }
        | DavPath::Inbox { user }
        | DavPath::InboxItem { user, .. }
        | DavPath::Outbox { user }
        | DavPath::Book { user, .. }
        | DavPath::Card { user, .. }
        | DavPath::Files { user, .. } => user,
    };
    if of_user != own {
        return Err(not_found());
    }
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    match path {
        DavPath::Principal { .. } => {
            let id = own.to_string();
            blocking(move || principal(&data, &id)).await
        }
        DavPath::CalHome { .. } => Ok(Resource::CalHome),
        DavPath::CardHome { .. } => Ok(Resource::CardHome),
        DavPath::FileHome { .. } => Ok(Resource::FileHome),
        DavPath::Files { entry, names, .. } => {
            let Some(entry) = mapping.file(entry).cloned() else { return Err(not_found()) };
            if names.is_empty() {
                return Ok(Resource::FileEntryRoot(entry));
            }
            let Some(files) = state.cx.files() else {
                tracing::error!(event = "dav_no_data", "the binary gave the package no files service");
                return Err(server_error());
            };
            let walk = Walk { data, files, entry, user: own.to_string() };
            let names = names.clone();
            blocking(move || walk.resource(&names)).await
        }
        // The calendars, the address books and scheduling come in dav-3 to dav-5.
        _ => Ok(Resource::Missing { parent: None }),
    }
}

/// Runs `work` in `spawn_blocking` (spec 7.3).
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, DavError> + Send + 'static) -> Result<T, DavError> {
    tokio::task::spawn_blocking(work).await.map_err(|_| server_error())?
}

/// The principal of the user `id`, from the `users` row that the user reads.
fn principal(data: &PackageData, id: &str) -> Result<Resource, DavError> {
    let row = data.get("users", id).map_err(|error| read_error(&error))?.unwrap_or_default();
    let text = |key: &str| match row.get(key) {
        Some(Value::Text(text)) => text.clone(),
        _ => String::new(),
    };
    Ok(Resource::Principal(UserView { id: id.to_string(), name: text("name"), email: text("email") }))
}

/// The name that a client sees for a row whose real name is `name`, when it is the second or a later row of that name in
/// its folder (plan ruling 15): `<stem> (<last 6 id characters>).<ext>`, or `<name> (<6 characters>)` with no extension.
#[must_use]
pub fn shown_name(name: &str, id: &str) -> String {
    let tail: String = id.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} ({tail}){}", &name[..dot], &name[dot..]),
        _ => format!("{name} ({tail})"),
    }
}

/// The real name and the id tail of a shown name of the form of [`shown_name`]; `None` for another form.
fn real_of_shown(shown: &str) -> Option<(String, String)> {
    let (stem, ext) = match shown.rfind('.') {
        Some(dot) if dot > 0 && shown[..dot].ends_with(')') => (&shown[..dot], &shown[dot..]),
        _ => (shown, ""),
    };
    let open = stem.strip_suffix(')')?.rfind(" (")?;
    let tail = &stem[open + 2..stem.len() - 1];
    (tail.chars().count() == 6 && open > 0).then(|| (format!("{}{ext}", &stem[..open]), tail.to_string()))
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn eq(name: &str, text: &str) -> Expr {
    Expr::Eq(field(name), Box::new(Expr::Value(Scalar::Text(text.to_string()))))
}

fn by_id() -> [OrderTerm; 1] {
    [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }]
}

fn text_of<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
    match row.get(key) {
        Some(Value::Text(text)) if !text.is_empty() => Some(text),
        _ => None,
    }
}

/// The walk of a file path from the user's roots, by names (spec 9.4; plan ruling 15).
struct Walk {
    data: PackageData,
    files: PackageFiles,
    entry: FileEntry,
    user: String,
}

impl Walk {
    fn find(&self, filter: Vec<Expr>) -> Result<Vec<Row>, DavError> {
        self.data.find(&self.entry.items, Some(&Expr::And(filter)), &by_id(), None).map_err(|error| read_error(&error))
    }

    /// The condition that a row is not soft-deleted, when the entry has the column.
    fn live(&self) -> Option<Expr> {
        self.entry.deleted_at.as_ref().map(|column| Expr::IsNull(field(column)))
    }

    fn is_live(&self, row: &Row) -> bool {
        self.entry.deleted_at.as_ref().is_none_or(|column| matches!(row.get(column), None | Some(Value::Null)))
    }

    fn is_folder(&self, row: &Row) -> bool {
        matches!(row.get(&self.entry.folder), Some(Value::Bool(true)))
    }

    /// The rows of the user's roots whose real name is `name`: the user's own rows with an empty parent, and each row that
    /// a members row names for the user and whose parent the user cannot read (a shared root). In id order, each one time.
    fn roots_named(&self, name: &str) -> Result<Vec<Row>, DavError> {
        let mut filter = vec![Expr::IsNull(field(&self.entry.parent)), eq(&self.entry.owner, &self.user), eq(&self.entry.name_field, name)];
        filter.extend(self.live());
        let mut rows = self.find(filter)?;
        if let Some(members) = &self.entry.members {
            let shares = self
                .data
                .find(&members.collection, Some(&eq(&members.user, &self.user)), &by_id(), None)
                .map_err(|error| read_error(&error))?;
            for share in &shares {
                let Some(item) = text_of(share, &members.item) else { continue };
                let Some(row) = self.data.get(&self.entry.items, item).map_err(|error| read_error(&error))? else { continue };
                if !self.is_live(&row) || text_of(&row, &self.entry.name_field) != Some(name) {
                    continue;
                }
                let parent_hidden = match text_of(&row, &self.entry.parent) {
                    None => true,
                    Some(parent) => self.data.get(&self.entry.items, parent).map_err(|error| read_error(&error))?.is_none(),
                };
                if parent_hidden {
                    rows.push(row);
                }
            }
        }
        rows.sort_by(|a, b| text_of(a, "id").cmp(&text_of(b, "id")));
        rows.dedup_by(|a, b| text_of(a, "id") == text_of(b, "id"));
        Ok(rows)
    }

    /// The rows of the folder `parent` whose real name is `name`, in id order.
    fn children_named(&self, parent: &str, name: &str) -> Result<Vec<Row>, DavError> {
        let mut filter = vec![eq(&self.entry.parent, parent), eq(&self.entry.name_field, name)];
        filter.extend(self.live());
        self.find(filter)
    }

    /// The row that a client sees at `name` in the folder `parent` (`None`: the root folder of the entry). The first row of
    /// a name in id order keeps the name; each later row has its shown name.
    fn named(&self, parent: Option<&str>, name: &str) -> Result<Option<Row>, DavError> {
        let rows_of = |real: &str| match parent {
            None => self.roots_named(real),
            Some(parent) => self.children_named(parent, real),
        };
        if let Some(first) = rows_of(name)?.into_iter().next() {
            return Ok(Some(first));
        }
        let Some((real, _)) = real_of_shown(name) else { return Ok(None) };
        let rows = rows_of(&real)?;
        Ok(rows.into_iter().skip(1).find(|row| text_of(row, "id").is_some_and(|id| shown_name(&real, id) == name)))
    }

    /// The resource of a row that the walk found.
    fn row_resource(&self, row: Row) -> Result<Resource, DavError> {
        if self.is_folder(&row) {
            return Ok(Resource::Folder(self.entry.clone(), row));
        }
        let record = match text_of(&row, &self.entry.file) {
            None => None,
            Some(id) => self.files.get(id).map_err(|_| {
                tracing::error!(event = "dav_read_failed", "the file record of a row cannot be read");
                server_error()
            })?,
        };
        Ok(Resource::File(self.entry.clone(), row, record.map(Box::new)))
    }

    /// The resource at `names` below the root folder of the entry.
    fn resource(&self, names: &[String]) -> Result<Resource, DavError> {
        let mut folder: Option<Row> = None;
        for (index, name) in names.iter().enumerate() {
            let parent = folder.as_ref().and_then(|row| text_of(row, "id"));
            let Some(row) = self.named(parent, name)? else {
                if index + 1 < names.len() {
                    return Ok(Resource::Missing { parent: None });
                }
                let parent = match folder {
                    None => Resource::FileEntryRoot(self.entry.clone()),
                    Some(row) => Resource::Folder(self.entry.clone(), row),
                };
                return Ok(Resource::Missing { parent: Some(Box::new(parent)) });
            };
            if index + 1 == names.len() {
                return self.row_resource(row);
            }
            if !self.is_folder(&row) {
                return Ok(Resource::Missing { parent: None });
            }
            folder = Some(row);
        }
        Ok(Resource::FileEntryRoot(self.entry.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shown_name_has_the_tail_of_the_id_and_parses_back() {
        let id = "01JABCDEFGHJKMNPQRSTVWXYZ9";
        assert_eq!(shown_name("a.txt", id), "a (VWXYZ9).txt");
        assert_eq!(shown_name("README", id), "README (VWXYZ9)");
        assert_eq!(shown_name(".hidden", id), ".hidden (VWXYZ9)");
        assert_eq!(shown_name("a.tar.gz", id), "a.tar (VWXYZ9).gz");
        for name in ["a.txt", "README", ".hidden", "a.tar.gz", "x (1).txt"] {
            assert_eq!(real_of_shown(&shown_name(name, id)), Some((name.to_string(), "VWXYZ9".to_string())), "{name}");
        }
        assert_eq!(real_of_shown("a.txt"), None);
        assert_eq!(real_of_shown("a (1).txt"), None);
        assert_eq!(real_of_shown(" (VWXYZ9)"), None);
    }
}
