//! The resolver: a parsed path to a resource, read as the signed-in user (spec 12). Each read is a call of the act-as-user
//! handle in `spawn_blocking`, so a row that the read rule hides is missing, the same as a row that does not exist. A row
//! with its soft-delete column set is missing too (spec ruling 17).

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::files::FileRecord;
use ferrobase_data::{Direction, Expr, MAX_LIMIT, Nulls, OrderTerm, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataError, PackageData, PackageFiles};

use crate::auth::server_error;
use crate::caldav::home::CalendarRef;
use crate::carddav::home::BookRef;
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
    /// The principal collection: its one member is the principal of the signed-in user.
    Principals,
    /// The principal of the signed-in user.
    Principal(UserView),
    /// The calendar home: the calendars of the user, the inbox and the outbox.
    CalHome,
    /// A calendar of the home of the user (boxed: it is the largest kind).
    Calendar(Box<CalendarRef>),
    /// A live calendar object that the user reads: its calendar and its row (spec 10.1, 12; ruling P4).
    CalObject(Box<CalendarRef>, Row),
    /// The scheduling inbox of the user (its members come with dav-5).
    Inbox,
    /// The scheduling outbox of the user.
    Outbox,
    /// The address-book home: the address books of the user.
    CardHome,
    /// An address book of the home of the user (boxed, as a calendar).
    Book(Box<BookRef>),
    /// A live card that the user reads: its address book and its row (spec 10.1, 12; ruling P4).
    Card(Box<BookRef>, Row),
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

impl Resource {
    /// True for a resource that is a collection: each kind but a file, a calendar object, a card and a missing resource.
    #[must_use]
    pub fn is_collection(&self) -> bool {
        !matches!(self, Resource::File(..) | Resource::CalObject(..) | Resource::Card(..) | Resource::Missing { .. })
    }
}

/// The row that `user` sees at `name` in the folder `parent` of `entry` (`None`: the root folder of the entry), by its real
/// name or by its shown name (plan ruling 15).
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn row_named(
    state: &DavState,
    user: &VerifiedUser,
    entry: &FileEntry,
    parent: Option<String>,
    name: &str,
) -> Result<Option<Row>, DavError> {
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let walk = Walk::new(state, data, entry.clone(), user.id.as_str())?;
    let name = name.to_string();
    blocking(move || walk.named(parent.as_deref(), &name)).await
}

/// A 404 with no detail.
pub(crate) fn not_found() -> DavError {
    DavError::Status { status: 404, precondition: None, code: "not_found" }
}

/// The refusal of a read of a data handle: 503 for a stopped read or a write in read-only mode (the fallback of
/// `write_refusal`, which maps `write_conflict` itself), else 500.
pub(crate) fn read_error(error: &DataError) -> DavError {
    match error {
        DataError::Busy => return DavError::Busy { retry_after: 1 },
        DataError::ReadOnly => return DavError::ReadOnly,
        _ => {}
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
        DavPath::Principals => return Ok(Resource::Principals),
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
            let walk = Walk::new(state, data, entry, own)?;
            let names = names.clone();
            blocking(move || walk.resource(&names)).await
        }
        DavPath::Calendar { entry, parent, .. } => crate::caldav::home::resolve_calendar(state, user, mapping, entry, parent).await,
        DavPath::CalObject { entry, parent, href, .. } => {
            crate::caldav::home::resolve_object(state, user, mapping, entry, parent, href).await
        }
        DavPath::Book { entry, parent, .. } => crate::carddav::home::resolve_book(state, user, mapping, entry, parent).await,
        DavPath::Card { entry, parent, href, .. } => crate::carddav::home::resolve_card(state, user, mapping, entry, parent, href).await,
        DavPath::Inbox { .. } => Ok(Resource::Inbox),
        DavPath::Outbox { .. } => Ok(Resource::Outbox),
        // The items of the inbox come in dav-5.
        _ => Ok(Resource::Missing { parent: None }),
    }
}

/// The members of the collection `resource` at `path` for `user`, each with its path, in the order of a `Depth: 1`
/// answer: the calendars of the user, then the inbox and the outbox (the calendar home), the address books of the user
/// (the address-book home), the folder of each file entry (the file home), the roots and the shared roots of the user
/// (the root folder of an entry), the rows of a folder, the objects of a calendar, each at its `href` or
/// `<row id>.ics`, or the cards of an address book, each at its `href` or `<row id>.vcf`. A name that two rows of a folder have is shown with
/// its id for the second and later rows (plan ruling 15). Each other resource has no members.
///
/// A list has at most `maxTreeItems` rows: a longer list is cut, with a `warn` line `dav_list_cut`.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn members(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    path: &DavPath,
    resource: &Resource,
) -> Result<Vec<(DavPath, Resource)>, DavError> {
    let own = user.id.as_str().to_string();
    let (entry, names, folder) = match (path, resource) {
        // No other user's principal is listed (spec ruling 12).
        (DavPath::Principals, Resource::Principals) => {
            let view = user_view(state, user).await?;
            return Ok(vec![(DavPath::Principal { user: own }, Resource::Principal(view))]);
        }
        (DavPath::CalHome { .. }, Resource::CalHome) => {
            let calendars = crate::caldav::home::calendars_in(state, user, mapping).await?;
            let mut members: Vec<(DavPath, Resource)> = calendars
                .into_iter()
                .map(|calendar| {
                    let path =
                        DavPath::Calendar { user: own.clone(), entry: calendar.entry.name.clone(), parent: calendar.parent_id.clone() };
                    (path, Resource::Calendar(Box::new(calendar)))
                })
                .collect();
            members.push((DavPath::Inbox { user: own.clone() }, Resource::Inbox));
            members.push((DavPath::Outbox { user: own.clone() }, Resource::Outbox));
            return Ok(members);
        }
        (DavPath::Calendar { .. }, Resource::Calendar(calendar)) => {
            return crate::caldav::home::objects_in(state, user, calendar).await;
        }
        (DavPath::CardHome { .. }, Resource::CardHome) => {
            let books = crate::carddav::home::books_in(state, user, mapping).await?;
            let members = books.into_iter().map(|book| {
                let path = DavPath::Book { user: own.clone(), entry: book.entry.name.clone(), parent: book.parent_id.clone() };
                (path, Resource::Book(Box::new(book)))
            });
            return Ok(members.collect());
        }
        (DavPath::Book { .. }, Resource::Book(book)) => {
            return crate::carddav::home::cards_in(state, user, book).await;
        }
        (DavPath::FileHome { .. }, Resource::FileHome) => {
            let members = mapping.files.iter().map(|entry| {
                let path = DavPath::Files { user: own.clone(), entry: entry.name.clone(), names: Vec::new() };
                (path, Resource::FileEntryRoot(entry.clone()))
            });
            return Ok(members.collect());
        }
        (DavPath::Files { names, .. }, Resource::FileEntryRoot(entry)) => (entry.clone(), names.clone(), None),
        (DavPath::Files { names, .. }, Resource::Folder(entry, row)) => {
            let Some(id) = text_of(row, "id") else { return Err(server_error()) };
            (entry.clone(), names.clone(), Some(id.to_string()))
        }
        _ => return Ok(Vec::new()),
    };
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let walk = Walk::new(state, data, entry, &own)?;
    blocking(move || {
        let rows = match &folder {
            None => walk.roots(None)?,
            Some(id) => walk.children(id, None)?,
        };
        let mut out = Vec::with_capacity(rows.len());
        for (shown, row) in walk.shown(rows) {
            let mut child = names.clone();
            child.push(shown);
            let path = DavPath::Files { user: own.clone(), entry: walk.entry.name.clone(), names: child };
            out.push((path, walk.row_resource(row)?));
        }
        Ok(out)
    })
    .await
}

/// The rows that `user` sees in the folder `parent` of `entry` (`None`: the root folder of the entry), each with the name
/// that a client sees (plan ruling 15) and its stored file, in id order; at most `maxTreeItems` rows.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn shown_rows(
    state: &DavState,
    user: &VerifiedUser,
    entry: &FileEntry,
    parent: Option<&str>,
) -> Result<Vec<(String, Row, Option<FileRecord>)>, DavError> {
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let walk = Walk::new(state, data, entry.clone(), user.id.as_str())?;
    let parent = parent.map(str::to_string);
    blocking(move || {
        let rows = match &parent {
            None => walk.roots(None)?,
            Some(id) => walk.children(id, None)?,
        };
        let mut out = Vec::with_capacity(rows.len());
        for (shown, row) in walk.shown(rows) {
            let record = match walk.row_resource(row.clone())? {
                Resource::File(_, _, record) => record.map(|record| *record),
                _ => None,
            };
            out.push((shown, row, record));
        }
        Ok(out)
    })
    .await
}

/// A row of a sync read again as the user (spec 17.2).
#[derive(Debug, Clone, PartialEq)]
pub enum Reread {
    /// A live row of the folder that the user reads: its id, the name that the user sees (plan ruling 15) and its
    /// resource.
    Member {
        /// The row id.
        id: String,
        /// The name of the row in the folder.
        name: String,
        /// The resource of the row (boxed: it is the largest part of a row).
        resource: Box<Resource>,
    },
    /// A row that is not a member for the user: hidden by the rules, gone, soft-deleted (the staging mark of a COPY
    /// included) or in another folder. It carries no name: a gone member has the name that `dav` gave the user before
    /// ([`crate::sync`]), never a name read now.
    Gone {
        /// The row id.
        id: String,
    },
}

/// The rows `ids` of `entry`, each read again as `user` through the act-as-user handle: a member when the row is live,
/// in the folder `folder` and readable; else gone. The name of a member is the one that a listing of the folder gives
/// it (plan ruling 15): one read of the rows of its real name, for each real name.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn reread(
    state: &DavState,
    user: &VerifiedUser,
    entry: &FileEntry,
    folder: &str,
    ids: Vec<String>,
) -> Result<Vec<Reread>, DavError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let walk = Walk::new(state, data, entry.clone(), user.id.as_str())?;
    let folder = folder.to_string();
    blocking(move || {
        let mut shown_of: std::collections::BTreeMap<String, Vec<(String, String)>> = std::collections::BTreeMap::new();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(row) = walk.data.get(&walk.entry.items, &id).map_err(|error| read_error(&error))? else {
                out.push(Reread::Gone { id });
                continue;
            };
            let Some(name) = text_of(&row, &walk.entry.name_field).map(str::to_string) else {
                out.push(Reread::Gone { id });
                continue;
            };
            if !walk.is_live(&row) || text_of(&row, &walk.entry.parent) != Some(folder.as_str()) {
                out.push(Reread::Gone { id });
                continue;
            }
            if !shown_of.contains_key(&name) {
                let rows = walk.children(&folder, Some(&name))?;
                let shown = walk.shown(rows).into_iter().filter_map(|(shown, row)| Some((text_of(&row, "id")?.to_string(), shown)));
                shown_of.insert(name.clone(), shown.collect());
            }
            let shown = shown_of.get(&name).and_then(|rows| rows.iter().find(|(row_id, _)| *row_id == id)).map(|(_, shown)| shown.clone());
            match shown {
                Some(shown) => out.push(Reread::Member { id, name: shown, resource: Box::new(walk.row_resource(row)?) }),
                // A row that the list of its name does not hold (a list cut at `maxTreeItems`, or a write between the
                // reads) has no name that a client sees.
                None => out.push(Reread::Gone { id }),
            }
        }
        Ok(out)
    })
    .await
}

/// The user of the principal of `user`, from the `users` row that the user reads.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn user_view(state: &DavState, user: &VerifiedUser) -> Result<UserView, DavError> {
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let id = user.id.as_str().to_string();
    match blocking(move || principal(&data, &id)).await? {
        Resource::Principal(view) => Ok(view),
        _ => Err(server_error()),
    }
}

/// Runs `work` in `spawn_blocking` (spec 7.3).
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, DavError> + Send + 'static) -> Result<T, DavError> {
    ferrobase_spawn::spawn_blocking(work).await.map_err(|_| server_error())?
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

/// The text of the column `key` of `row`; `None` for no value and for an empty text.
pub(crate) fn text_of<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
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
    /// The most rows of one read (`maxTreeItems`).
    limit: usize,
}

impl Walk {
    fn new(state: &DavState, data: PackageData, entry: FileEntry, user: &str) -> Result<Walk, DavError> {
        let Some(files) = state.cx.files() else {
            tracing::error!(event = "dav_no_data", "the binary gave the package no files service");
            return Err(server_error());
        };
        Ok(Walk { data, files, entry, user: user.to_string(), limit: state.settings.max_tree_items })
    }

    /// The rows of `collection` that match `filter`, in id order, at most `limit`: a longer list is cut, with a `warn`
    /// line (deferred finding M6 of Task 6: no read of a request is unbounded). The read goes in pages of at most
    /// `MAX_LIMIT` rows (the most of one query), each after the last id of the page before.
    fn bounded(&self, collection: &str, filter: &Expr) -> Result<Vec<Row>, DavError> {
        let mut rows: Vec<Row> = Vec::new();
        loop {
            let want = self.limit.saturating_add(1).saturating_sub(rows.len()).min(MAX_LIMIT);
            let mut page_filter = vec![filter.clone()];
            if let Some(last) = rows.last().and_then(|row| text_of(row, "id")) {
                page_filter.push(Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(last.to_string())))));
            }
            let page =
                self.data.find(collection, Some(&Expr::And(page_filter)), &by_id(), Some(want)).map_err(|error| read_error(&error))?;
            let full = page.len() == want;
            rows.extend(page);
            if !full || rows.len() > self.limit {
                break;
            }
        }
        if rows.len() > self.limit {
            rows.truncate(self.limit);
            tracing::warn!(event = "dav_list_cut", entry = %self.entry.name, limit = self.limit, "a list of rows is cut at maxTreeItems");
        }
        Ok(rows)
    }

    fn find(&self, filter: Vec<Expr>) -> Result<Vec<Row>, DavError> {
        self.bounded(&self.entry.items, &Expr::And(filter))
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

    /// The user's roots, each one time in id order: the user's own rows with an empty parent, and each row that a members
    /// row names for the user and whose parent the user cannot read (a shared root). With `name`, only the rows whose real
    /// name it is. The share rows of the user are read one time, at most `maxTreeItems` of them.
    fn roots(&self, name: Option<&str>) -> Result<Vec<Row>, DavError> {
        let mut filter = vec![Expr::IsNull(field(&self.entry.parent)), eq(&self.entry.owner, &self.user)];
        filter.extend(name.map(|name| eq(&self.entry.name_field, name)));
        filter.extend(self.live());
        let mut rows = self.find(filter)?;
        if let Some(members) = &self.entry.members {
            let shares = self.bounded(&members.collection, &eq(&members.user, &self.user))?;
            for share in &shares {
                let Some(item) = text_of(share, &members.item) else { continue };
                let Some(row) = self.data.get(&self.entry.items, item).map_err(|error| read_error(&error))? else { continue };
                if !self.is_live(&row) || name.is_some_and(|name| text_of(&row, &self.entry.name_field) != Some(name)) {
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

    /// The rows of the folder `parent`, in id order; with `name`, only the rows whose real name it is.
    fn children(&self, parent: &str, name: Option<&str>) -> Result<Vec<Row>, DavError> {
        let mut filter = vec![eq(&self.entry.parent, parent)];
        filter.extend(name.map(|name| eq(&self.entry.name_field, name)));
        filter.extend(self.live());
        self.find(filter)
    }

    /// The name that a client sees for each row of `rows` (in id order): the first row of a real name keeps it, each later
    /// row has its shown name (plan ruling 15).
    fn shown(&self, rows: Vec<Row>) -> Vec<(String, Row)> {
        let mut seen = std::collections::BTreeSet::new();
        rows.into_iter()
            .filter_map(|row| {
                let (name, id) = (text_of(&row, &self.entry.name_field)?.to_string(), text_of(&row, "id")?.to_string());
                let shown = if seen.insert(name.clone()) { name } else { shown_name(&name, &id) };
                Some((shown, row))
            })
            .collect()
    }

    /// The row that a client sees at `name` in the folder `parent` (`None`: the root folder of the entry). The first row of
    /// a name in id order keeps the name; each later row has its shown name.
    fn named(&self, parent: Option<&str>, name: &str) -> Result<Option<Row>, DavError> {
        let rows_of = |real: &str| match parent {
            None => self.roots(Some(real)),
            Some(parent) => self.children(parent, Some(real)),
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

    /// A write in read-only mode (plan 9-1, ruling 14) is 503 `read_only` with `Retry-After`, through `read_error` (the
    /// fallback of each write refusal), not a 500. Mutation: drop the `ReadOnly` arm → 500.
    #[test]
    fn a_write_in_read_only_mode_is_503_with_retry_after() {
        let response = read_error(&DataError::ReadOnly).into_response();
        assert_eq!(response.status(), 503);
        let retry = response.headers().get(axum::http::header::RETRY_AFTER).and_then(|value| value.to_str().ok());
        assert_eq!(retry, Some(ferrobase_data::READ_ONLY_RETRY_AFTER_SECONDS.to_string().as_str()));
        assert_eq!(crate::files::write_refusal(&DataError::ReadOnly), DavError::ReadOnly);
    }

    /// Plan dav-4, Task 3e (condition c): a write whose guarded row changed in each attempt of the server
    /// (`write_conflict`) is 503 with `Retry-After: 1`: a DAV client sends a 503 again, and takes a 409 of a PUT as final.
    /// The twin: `conflict` stays 409 with no `Retry-After`.
    #[test]
    fn a_write_conflict_is_503_with_retry_after_1() {
        let response = crate::files::write_refusal(&DataError::WriteConflict).into_response();
        assert_eq!(response.status(), 503);
        let retry = response.headers().get(axum::http::header::RETRY_AFTER).and_then(|value| value.to_str().ok());
        assert_eq!(retry, Some("1"));
        let twin = crate::files::write_refusal(&DataError::Conflict).into_response();
        assert_eq!(twin.status(), 409);
        assert_eq!(twin.headers().get(axum::http::header::RETRY_AFTER), None);
    }
}
