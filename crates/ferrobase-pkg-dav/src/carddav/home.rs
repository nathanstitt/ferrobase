//! The address-book home and its books (spec 10.1, 12, 15; plan ruling 8; dav-2 ruling 23), as the calendar home of
//! `caldav::home`. Each read is a call of the act-as-user handle in `resolve::blocking`, so a book that the read rule
//! hides is missing, the same as a book that does not exist. A book is in the home of its owner and of each user that a
//! members row names; a soft-deleted book is in no home.

use std::collections::BTreeSet;
use std::sync::Arc;

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::expr::MAX_LITERALS;
use ferrobase_data::{Expr, Row, Scalar};
use ferrobase_packages::package_data::PackageData;

use crate::auth::server_error;
use crate::carddav::entry::BookEntryTyped;
use crate::dead_props::DeadProps;
use crate::error::{DavError, Precondition};
use crate::mapping::Mapping;
use crate::object::{ObjectEntry, object_named};
use crate::parent::{add_shared, bounded, bounded_without, data_of, eq, field, in_home, owned_filter};
use crate::path::DavPath;
use crate::resolve::{Resource, blocking, read_error, text_of};
use crate::state::DavState;

/// One address book of the home of a user.
#[derive(Debug, Clone, PartialEq)]
pub struct BookRef {
    /// The entry of the book.
    pub entry: Arc<BookEntryTyped>,
    /// The id of the parent row.
    pub parent_id: String,
    /// The parent row, as the user reads it.
    pub row: Row,
    /// True when the user cannot make a card in the book: the probe of dav-3 ruling 10 is refused.
    pub read_only: bool,
}

impl BookRef {
    /// True when the user of the home owns the book.
    #[must_use]
    pub fn is_owned_by(&self, user: &str) -> bool {
        text_of(&self.row, &self.entry.parent.owner) == Some(user)
    }

    /// The key of the book in `_dav_props` (spec 13.5): `<entry>:<row id>`.
    #[must_use]
    pub fn props_key(&self) -> String {
        format!("{}:{}", self.entry.name, self.parent_id)
    }
}

/// The probe of dav-3 ruling 10: true when the user cannot make a card in the book `id`.
fn read_only(data: &PackageData, entry: &BookEntryTyped, id: &str) -> Result<bool, DavError> {
    Ok(!crate::files::allowed(data.can_create(&entry.objects.collection, &entry.probe_row(id)))?)
}

/// The book `id` of `entry` when it is in the home of `user`.
fn book_at(data: &PackageData, entry: &Arc<BookEntryTyped>, user: &str, id: &str) -> Result<Option<BookRef>, DavError> {
    let Some(row) = data.get(&entry.parent.collection, id).map_err(|error| read_error(&error))? else { return Ok(None) };
    if !in_home(data, &entry.parent, user, &row)? {
        return Ok(None);
    }
    let read_only = read_only(data, entry, id)?;
    Ok(Some(BookRef { entry: entry.clone(), parent_id: id.to_string(), row, read_only }))
}

/// The resource of the book path `<entry>/<segment>` of `user`: the book whose id is `segment` when it is in the home,
/// else the book whose private segment of the user is `segment` (dav-2 ruling 23: the segments of this user and this
/// entry only), else a missing resource. An entry that the mapping does not have is missing too.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn resolve_book(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &str,
    segment: &str,
) -> Result<Resource, DavError> {
    let Some(entry) = mapping.book(entry).cloned() else { return Ok(Resource::Missing { parent: None }) };
    let data = data_of(state, user)?;
    let (db, own, segment) = (state.cx.db().clone(), user.id.as_str().to_string(), segment.to_string());
    blocking(move || {
        if let Some(found) = book_at(&data, &entry, &own, &segment)? {
            return Ok(Resource::Book(Box::new(found)));
        }
        for key in DeadProps::find_segment(&db, &own, &entry.name, &segment)? {
            let Some(id) = key.strip_prefix(&format!("{}:", entry.name)).map(str::to_string) else { continue };
            if let Some(found) = book_at(&data, &entry, &own, &id)? {
                return Ok(Resource::Book(Box::new(found)));
            }
        }
        Ok(Resource::Missing { parent: None })
    })
    .await
}

/// The resource of the card path `<entry>/<segment>/<name>` of `user`: the live card row at `name` of the book of the
/// path (read as the user, ruling P4), else a missing resource whose parent is the book, else (no book) a missing
/// resource with no parent.
///
/// # Errors
/// 507 `dav_row_too_large` (P7); 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn resolve_card(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &str,
    segment: &str,
    name: &str,
) -> Result<Resource, DavError> {
    let Resource::Book(book) = resolve_book(state, user, mapping, entry, segment).await? else {
        return Ok(Resource::Missing { parent: None });
    };
    let objects = ObjectEntry::of_book(&book.entry);
    let data = data_of(state, user)?;
    let (parent, name) = (book.parent_id.clone(), name.to_string());
    let row = blocking(move || object_named(&data, &objects, &parent, &name)).await?;
    Ok(match row {
        Some(row) => Resource::Card(book, row),
        None => Resource::Missing { parent: Some(Box::new(Resource::Book(book))) },
    })
}

/// The members of `book` (a Depth 1 listing): each live card row that `user` reads, in id order, at most
/// `maxTreeItems`, each at its name (its `href`, or `<row id>.vcf`). The rows are read in pages (P7) with their texts
/// taken out; a row larger than a page alone is left out with a `warn` line, and a longer list is cut with one.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage.
pub(crate) async fn cards_in(state: &DavState, user: &VerifiedUser, book: &BookRef) -> Result<Vec<(DavPath, Resource)>, DavError> {
    let objects = ObjectEntry::of_book(&book.entry);
    let data = data_of(state, user)?;
    let limit = state.settings.max_tree_items;
    let mut filter = vec![eq(&objects.map.parent, &book.parent_id)];
    filter.extend(objects.map.deleted_at.as_ref().map(|column| Expr::IsNull(field(column))));
    let (entry, filter) = (objects.clone(), Expr::And(filter));
    let rows = blocking(move || bounded_without(&data, &entry.map.collection, &filter, limit, Some(&entry.map.raw))).await?;
    let own = user.id.as_str();
    Ok(rows
        .into_iter()
        .map(|row| {
            let path = DavPath::Card {
                user: own.to_string(),
                entry: book.entry.name.clone(),
                parent: book.parent_id.clone(),
                href: objects.name_of(&row),
            };
            (path, Resource::Card(Box::new(book.clone()), row))
        })
        .collect())
}

/// The most members of one group card (R-C5): a group with more is refused as a group with a member that names no card.
pub const MAX_MEMBERS: usize = 1_000;

/// 403 `need-privileges` `dav_group_member_invalid` (ruling 11): a member of a group that does not name a live card of
/// the same book that the user reads. A hidden card, a card of another book and a UID of no card get this one answer.
#[must_use]
pub fn group_member_invalid() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::dav("need-privileges")), code: GROUP_MEMBER_INVALID }
}

/// The code of [`group_member_invalid`]: also the reason of the refusal of the write guard of cards
/// (the module `carddav::guard`) on each other write path.
pub const GROUP_MEMBER_INVALID: &str = "dav_group_member_invalid";

/// True when the `kind` index column of the card `row` of `entry` is `group` (fix round 2 of Task 3). False for an entry
/// with no `kind` column and for a row of another value.
#[must_use]
pub(crate) fn row_is_group(entry: &ObjectEntry, row: &Row) -> bool {
    entry.map.index.get("kind").and_then(|column| text_of(row, column)) == Some("group")
}

/// True when each UID of `uids` (at most [`MAX_MEMBERS`], each once) is the UID of a live card of `entry` in the book
/// `book` that `data` reads (ruling 11, R-C5; S1: `data` is the handle of the user, so a hidden card is not found).
///
/// The read is one `In` of at most `MAX_LITERALS` UIDs, in pages of rows. `PackageData` has no column projection, so
/// each page reads the full rows, the raw text too, and the raw text is then dropped: a group of 1,000 members of large
/// cards reads the text of each member card one time, in pages of at most `PAGE_BYTES`.
///
/// The UID check keeps one live card of a UID in a book, but the web app can write more. A read of a UID set is limited
/// to one row for each UID of the set. When the read gives that many rows and a UID is not found yet, the next read
/// asks only for the UIDs that are not found. Each such read finds at least one more UID, so a chunk takes at most
/// `MAX_LITERALS` reads, and a UID is never refused because the rows of other UIDs filled the limit.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage and for an entry with no UID column (the entry check refuses
/// it).
pub(crate) fn members_readable(data: &PackageData, entry: &ObjectEntry, book: &str, uids: &[String]) -> Result<bool, DavError> {
    let column = entry.map.index.get("uid").ok_or_else(server_error)?;
    for chunk in uids.chunks(MAX_LITERALS) {
        let mut left: BTreeSet<&str> = chunk.iter().map(String::as_str).collect();
        while !left.is_empty() {
            let literals = left.iter().map(|uid| Scalar::Text((*uid).to_string())).collect();
            let mut filter = vec![eq(&entry.map.parent, book), Expr::In(field(column), literals)];
            filter.extend(entry.map.deleted_at.as_ref().map(|deleted| Expr::IsNull(field(deleted))));
            let limit = left.len();
            let rows = bounded_without(data, &entry.map.collection, &Expr::And(filter), limit, Some(&entry.map.raw))?;
            let before = left.len();
            for row in &rows {
                if let Some(uid) = text_of(row, column) {
                    left.remove(uid);
                }
            }
            // Fewer rows than the limit is the whole set: a UID that is left names no card that the user reads. A read
            // that finds no new UID cannot find one later.
            if rows.len() < limit || left.len() == before {
                return Ok(left.is_empty());
            }
        }
    }
    Ok(true)
}

/// The keys of `user` whose private segment of `entry` is `segment` and whose row is not a book of the home now (gone,
/// soft-deleted, or not readable): the keys that MKCOL may leave in place (S23). `None` when one of them is a book of
/// the home.
pub(crate) fn stale_segment_keys(
    data: &PackageData,
    db: &ferrobase_data::package_scope::PackageDb,
    entry: &Arc<BookEntryTyped>,
    user: &str,
    segment: &str,
) -> Result<Option<Vec<String>>, DavError> {
    let keys = DeadProps::find_segment(db, user, &entry.name, segment)?;
    for key in &keys {
        let Some(id) = key.strip_prefix(&format!("{}:", entry.name)) else { continue };
        if book_at(data, entry, user, id)?.is_some() {
            return Ok(None);
        }
    }
    Ok(Some(keys))
}

/// The books of `user` in the home, read with the entries of `mapping` (S24: the mapping of the request): for each entry
/// in mapping order, the live books that the user owns (by id), then the live books of other users that a members row
/// names for the user (in the order of the members rows). At most `maxTreeItems` books: a longer list is cut, with a
/// `warn` line `dav_list_cut`.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn books_in(state: &DavState, user: &VerifiedUser, mapping: &Mapping) -> Result<Vec<BookRef>, DavError> {
    if mapping.books.is_empty() {
        return Ok(Vec::new());
    }
    let data = data_of(state, user)?;
    let (entries, own, limit) = (mapping.books.clone(), user.id.as_str().to_string(), state.settings.max_tree_items);
    blocking(move || {
        let mut out: Vec<BookRef> = Vec::new();
        for entry in &entries {
            let left = limit.saturating_sub(out.len());
            let mut rows = bounded(&data, &entry.parent.collection, &owned_filter(&entry.parent, &own), left)?;
            add_shared(&data, &entry.parent, &own, left.saturating_sub(rows.len()), &mut rows)?;
            for row in rows {
                let Some(id) = text_of(&row, "id").map(str::to_string) else { continue };
                let read_only = read_only(&data, entry, &id)?;
                out.push(BookRef { entry: entry.clone(), parent_id: id, row, read_only });
            }
            if out.len() >= limit {
                out.truncate(limit);
                break;
            }
        }
        Ok(out)
    })
    .await
}
