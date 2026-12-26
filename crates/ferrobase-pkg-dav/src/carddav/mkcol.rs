//! The extended MKCOL of an address book (RFC 5689; spec 13.2; plan ruling 8, R-C3, R-C4; dav-2 ruling 23). CardDAV has
//! no MKADDRESSBOOK: a body whose resource types are `collection` and `addressbook` makes a book. A new book is a parent
//! row that the act-as-user handle inserts, with `owner` the user and the mapped properties of the body; each other
//! property of the body is a dead property of the user. The steps from the privilege probe to the commit are the shared
//! flow `parent::make_parent`, a private item of the crate (with MKCALENDAR): the first entry that the user may create
//! in, the limit of R-C4 under the gate, and one transaction that makes one row for one segment (S23).

use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::PackageData;

use crate::carddav::entry::BookEntryTyped;
use crate::carddav::props::is_book_name;
use crate::error::{DavError, Precondition};
use crate::files::refusal;
use crate::hooks::KIND_ADDRESSBOOKS;
use crate::methods::make_parent::{Kind, Planned, at, make_parent};
use crate::methods::proppatch::display_text;
use crate::methods::{Target, lock};
use crate::parent::stale_segment_keys;
use crate::path::DavPath;
use crate::resolve::Resource;
use crate::xml::names::{NS_CARDDAV, NS_DAV, PropName};
use crate::xml::read::{PatchOp, RequestBody, XmlValue, read_body};

/// The most live address books that one user owns in all the address-book entries (R-C4).
pub const MAX_BOOKS: usize = 1000;

/// The name of a new book whose body has no `displayname`.
const DEFAULT_NAME: &str = "Contacts";

/// The resource types of an address book, sorted.
fn book_types() -> Vec<PropName> {
    let mut types = vec![PropName::dav("collection"), PropName::new(NS_CARDDAV, "addressbook")];
    types.sort_by(|a, b| (a.ns.as_str(), a.local.as_str()).cmp(&(b.ns.as_str(), b.local.as_str())));
    types
}

/// 403 `valid-resourcetype` `dav_mkcol_needs_addressbook` (R-C3): a MKCOL in a card home or at a book path that does not
/// make an address book.
fn needs_addressbook() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::dav("valid-resourcetype")), code: "dav_mkcol_needs_addressbook" }
}

/// The answer of a MKCOL at a card path (the home or a book path): an extended MKCOL whose resource types are
/// `collection` and `addressbook` at a missing book path makes a book with the other properties of its `set`; a plain
/// MKCOL (no body), another resource type and a MKCOL of the home are 403 `dav_mkcol_needs_addressbook`.
///
/// # Errors
/// As [`make_book`]; 403 as above; 405 when the book path has a resource; 413 for a body over `maxXmlBytes`; 415 for a
/// body of another kind.
pub async fn mkcol_book(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    if !matches!(target.path, DavPath::Book { .. }) {
        return Err(needs_addressbook());
    }
    if !matches!(target.resource, Resource::Missing { .. }) {
        return Err(refusal(405, "dav_exists"));
    }
    let state = target.state;
    let bytes = axum::body::to_bytes(body, state.settings.max_xml_bytes).await.map_err(|_| refusal(413, "dav_xml_too_large"))?;
    match read_body(&bytes, state.settings.xml_limits()) {
        Ok(Some(RequestBody::Mkcol { resource_types, set })) => {
            let mut types = resource_types;
            types.sort_by(|a, b| (a.ns.as_str(), a.local.as_str()).cmp(&(b.ns.as_str(), b.local.as_str())));
            types.dedup();
            if types != book_types() {
                return Err(needs_addressbook());
            }
            make_book(target, headers, set).await
        }
        Ok(None) => Err(needs_addressbook()),
        Ok(Some(_)) => Err(refusal(415, "dav_mkcol_body")),
        Err(error) => Err(error),
    }
}

/// The columns of a new book of `entry` for the properties `set`, and the dead properties of the user: `displayname`
/// (else [`DEFAULT_NAME`]) and `addressbook-description` go to their columns when the entry maps them; another live
/// property of a book is left out (the server gives its value); each other property is a dead property.
///
/// # Errors
/// 400 for a value that is not text.
fn columns_of(entry: &BookEntryTyped, user: &str, set: &[(PropName, XmlValue)]) -> Result<(Row, Vec<PatchOp>), DavError> {
    let parent = &entry.parent;
    let mut row = Row::from([(parent.owner.clone(), Value::Text(user.to_string()))]);
    if let Some(name) = &parent.name {
        row.insert(name.clone(), Value::Text(DEFAULT_NAME.to_string()));
    }
    let mut dead = Vec::new();
    for (name, value) in set {
        let column = match (name.ns.as_str(), name.local.as_str()) {
            (NS_DAV, "displayname") => parent.name.as_ref(),
            (NS_CARDDAV, "addressbook-description") => parent.description.as_ref(),
            _ => None,
        };
        let Some(column) = column else {
            if !is_book_name(name) && !crate::props::is_live_name(name) {
                dead.push(PatchOp::Set(name.clone(), value.clone()));
            }
            continue;
        };
        let text = display_text(&value.xml).ok_or_else(|| refusal(400, "dav_mkcol_value"))?;
        row.insert(column.clone(), Value::Text(text));
    }
    Ok((row, dead))
}

/// Makes an address book at the book path of `target` with the properties `set` (ruling 8).
///
/// # Errors
/// 403 `need-privileges` when the user may create in no entry, 403 `dav_mkcol_book_entry` for another entry name than
/// the first one that the user may create in, 403 `dav_book_limit` at [`MAX_BOOKS`] (R-C4), 405 when the segment names
/// a book of the home, 423 for a lock, the refusals of the hook and of the write; 503 in read-only mode.
pub async fn make_book(target: &Target<'_>, headers: &HeaderMap, set: Vec<(PropName, XmlValue)>) -> Result<Response, DavError> {
    let Target { user, mapping, path, resource, .. } = *target;
    let DavPath::Book { entry: entry_name, parent: segment, .. } = path else { return Err(needs_addressbook()) };
    lock::check(target, headers, vec![lock::written(path, resource)], &[]).await?;
    let own = user.id.as_str();
    let mut planned = Vec::with_capacity(mapping.books.len());
    for entry in &mapping.books {
        let (row, dead) = columns_of(entry, own, &set)?;
        planned.push(Planned { entry: entry.name.clone(), package: entry.package.clone(), parent: entry.parent.clone(), row, dead });
    }
    let kind = Kind {
        hook: KIND_ADDRESSBOOKS,
        refused: "dav_mkcol_book_refused",
        wrong_entry: "dav_mkcol_book_entry",
        limit_code: "dav_book_limit",
        limit: MAX_BOOKS,
    };
    let entries = mapping.books.clone();
    let stale = move |data: &PackageData, db: &PackageDb, index: usize, user: &str, segment: &str| {
        let entry = at(&entries, index)?;
        stale_segment_keys(data, db, &entry.parent, &entry.name, user, segment)
    };
    make_parent(target, entry_name, segment, planned, &kind, stale).await
}
