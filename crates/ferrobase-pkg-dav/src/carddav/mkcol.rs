//! The extended MKCOL of an address book (RFC 5689; spec 13.2; plan ruling 8, R-C3, R-C4; dav-2 ruling 23), as the
//! MKCALENDAR flow of `caldav::mkcalendar`. CardDAV has no MKADDRESSBOOK: a body whose resource types are `collection` and
//! `addressbook` makes a book. A new book is a parent row that the act-as-user handle inserts, with `owner` the user and
//! the mapped properties of the body; each other property of the body is a dead property of the user. Its entry is the
//! first entry of the mapping whose parent collection the user may create in: the `<entry>` segment of the path must
//! name it (else 403). The row has a new ULID; the client's segment of the path is a private property of the user, so
//! that the resolver finds the book at it. The insert, the check of the segment and the write of the segment and of the
//! dead properties are one transaction (`batch_also`): two requests for one segment make one row (S23).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataOp, PackageData};
use serde_json::json;

use crate::caldav::home::data_of;
use crate::carddav::entry::BookEntryTyped;
use crate::carddav::home::{owned_count, stale_segment_keys};
use crate::carddav::props::is_book_name;
use crate::dead_props::DeadProps;
use crate::error::{DavError, Precondition};
use crate::files::{allowed, new_row_id, refusal, write_refusal};
use crate::hooks::{HookEvent, HookTarget, KIND_ADDRESSBOOKS, call_hook_on};
use crate::mapping::Mapping;
use crate::methods::proppatch::display_text;
use crate::methods::{Target, lock};
use crate::path::DavPath;
use crate::resolve::{Resource, blocking};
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

/// Why the transaction of a new book refused it.
enum Refused {
    /// Another request made a book at the segment first.
    Exists,
    /// A dead property of the body is refused.
    Props,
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

/// `Ok` while `user` owns fewer than [`MAX_BOOKS`] live books in all the address-book entries of `mapping` (R-C4).
///
/// # Errors
/// 403 `dav_book_limit` at the limit; the errors of the read.
async fn over_limit(data: &PackageData, mapping: &Mapping, user: &str) -> Result<(), DavError> {
    let (data, entries, user) = (data.clone(), mapping.books.clone(), user.to_string());
    if blocking(move || owned_count(&data, &entries, &user, MAX_BOOKS)).await? >= MAX_BOOKS {
        return Err(DavError::Status { status: 403, precondition: None, code: "dav_book_limit" });
    }
    Ok(())
}

/// Makes an address book at the book path of `target` with the properties `set` (ruling 8).
///
/// # Errors
/// 403 `need-privileges` when the user may create in no entry, 403 `dav_mkcol_book_entry` for another entry name than
/// the first one that the user may create in, 403 `dav_book_limit` at [`MAX_BOOKS`] (R-C4), 405 when the segment names
/// a book of the home, 423 for a lock, the refusals of the hook and of the write; 503 in read-only mode.
pub async fn make_book(target: &Target<'_>, headers: &HeaderMap, set: Vec<(PropName, XmlValue)>) -> Result<Response, DavError> {
    let Target { state, user, mapping, path, resource, .. } = *target;
    let DavPath::Book { entry: entry_name, parent: segment, .. } = path else { return Err(needs_addressbook()) };
    lock::check(target, headers, vec![lock::written(path, resource)], &[]).await?;
    let own = user.id.as_str().to_string();
    let data = data_of(state, user)?;
    let mut planned: Vec<(Arc<BookEntryTyped>, Row, Vec<PatchOp>)> = Vec::new();
    for entry in &mapping.books {
        let (row, dead) = columns_of(entry, &own, &set)?;
        planned.push((entry.clone(), row, dead));
    }
    let (probe, probe_planned) = (data.clone(), planned.clone());
    let first = blocking(move || {
        for (index, (entry, row, _)) in probe_planned.iter().enumerate() {
            if allowed(probe.can_create(&entry.parent.collection, row))? {
                return Ok(Some(index));
            }
        }
        Ok(None)
    })
    .await?;
    let Some((entry, mut row, dead)) = first.and_then(|index| planned.into_iter().nth(index)) else {
        return Err(DavError::Status {
            status: 403,
            precondition: Some(Precondition::dav("need-privileges")),
            code: "dav_mkcol_book_refused",
        });
    };
    if entry.name != *entry_name {
        return Err(DavError::Status { status: 403, precondition: None, code: "dav_mkcol_book_entry" });
    }
    // The first count refuses early, before the hook; the second one runs under the gate (S20, R-C4).
    over_limit(&data, mapping, &own).await?;
    let (stale_data, db, stale_entry, stale_user, stale_segment) =
        (data.clone(), state.cx.db().clone(), entry.clone(), own.clone(), segment.clone());
    let Some(stale) = blocking(move || stale_segment_keys(&stale_data, &db, &stale_entry, &stale_user, &stale_segment)).await? else {
        return Err(refusal(405, "dav_exists"));
    };
    let set_json: serde_json::Map<String, serde_json::Value> =
        row.iter().map(|(key, value)| (key.clone(), serde_json::to_value(value).unwrap_or(serde_json::Value::Null))).collect();
    let input = json!({
        "kind": KIND_ADDRESSBOOKS,
        "entry": entry.name,
        "user": own,
        "resource": null,
        "create": true,
        "index": {},
        "set": set_json,
    });
    let answer = call_hook_on(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user(), HookTarget::Parent).await?;
    row.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))));
    let id = new_row_id(state)?;
    row.insert("id".to_string(), Value::Text(id.clone()));
    let key = format!("{}:{id}", entry.name);
    let (entry_name, segment, now) = (entry.name.clone(), segment.clone(), state.clock.now_ms());
    let insert = DataOp::Insert { collection: entry.parent.collection.clone(), row };
    // R-C4 (S20): one gate for the new calendars and the new books holds each other MKCALENDAR and MKCOL between the
    // second count and the commit of the insert. The also step of the insert cannot read a collection (the scope of the
    // package), so the count cannot run in its transaction.
    let gate = state.new_calendars.enter().await;
    over_limit(&data, mapping, &own).await?;
    // S23: the keys of the segment are read again in the transaction of the insert. A key that the read above did not
    // find as stale is a book that another request made: the insert rolls back.
    let insert_with_keys = move || {
        Ok(data.batch_also(vec![insert], move |tx| {
            let keys = DeadProps::find_segment_in(tx, &own, &entry_name, &segment)?;
            if keys.iter().any(|found| !stale.contains(found)) {
                return Ok(Err(Refused::Exists));
            }
            for old in &stale {
                DeadProps::clear_segment_in(tx, &own, old)?;
            }
            DeadProps::set_segment_in(tx, &own, &key, &segment, now)?;
            if !dead.is_empty() && DeadProps::write_in(tx, &own, &key, &dead, now)?.is_err() {
                return Ok(Err(Refused::Props));
            }
            Ok(Ok(()))
        }))
    };
    let written = gate.run(insert_with_keys).await?;
    match written {
        Ok(Ok(_)) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::CREATED;
            Ok(response)
        }
        Ok(Err(Refused::Exists)) => Err(refusal(405, "dav_exists")),
        Ok(Err(Refused::Props)) => Err(DavError::Status { status: 403, precondition: None, code: "dav_mkcol_props" }),
        Err(error) => Err(write_refusal(&error)),
    }
}
