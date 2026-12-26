//! `REPORT` (spec 13.2): `sync-collection` of a folder (RFC 6578; spec 17.2; plan ruling 12), of a calendar (plan dav-3
//! ruling 14, `crate::sync::calendar_sync`) and of an address book (`crate::sync::book_sync`). The file home and the root
//! folder of an entry are not one scope, so they do not support it (403 `supported-report`), and no other report of a
//! file resource exists in dav-2. A `Depth` other than `0` is 400 (RFC 6578 section 3.2). A CalDAV `calendar-query`
//! goes to [`crate::caldav::query`], a `calendar-multiget` to [`crate::caldav::multiget`], an `addressbook-query` to
//! [`crate::carddav::query`], an `addressbook-multiget` to [`crate::carddav::multiget`], and `expand-property`,
//! `principal-property-search` and `principal-search-property-set` to [`crate::principal_reports`].

use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;

use crate::error::{DavError, Precondition};
use crate::methods::lock::Walker;
use crate::methods::{Target, xml_body};
use crate::path::{DavPath, Href};
use crate::props::prop_values;
use crate::resolve::{Resource, text_of};
use crate::sync::{SyncMember, SyncScope, book_sync, calendar_sync, sync_collection};
use crate::xml::names::{NS_CALDAV, NS_CARDDAV, NS_DAV};
use crate::xml::read::{PropRequest, RequestBody};
use crate::xml::write::{MsResponse, Multistatus, multistatus_close};

/// 403 `supported-report`: the resource does not support the report.
pub(crate) fn unsupported() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::dav("supported-report")), code: "supported_report" }
}

/// A `Depth` of a REPORT: none or `0`.
fn check_depth(headers: &HeaderMap) -> Result<(), DavError> {
    match headers.get("depth").map(|value| value.to_str().map(str::trim)) {
        None | Some(Ok("0")) => Ok(()),
        _ => Err(DavError::Status { status: 400, precondition: None, code: "dav_depth_invalid" }),
    }
}

/// A `sync-level` of a `sync-collection`: `1` only (spec 17.2).
fn check_level(level: &str) -> Result<(), DavError> {
    match level.trim() {
        "1" => Ok(()),
        "infinite" => Err(DavError::Status {
            status: 403,
            precondition: Some(Precondition::dav("sync-traversal-supported")),
            code: "sync_traversal_supported",
        }),
        _ => Err(DavError::Status { status: 400, precondition: None, code: "dav_sync_level" }),
    }
}

/// The answer of a `REPORT`.
///
/// # Errors
/// 403 `supported-report` for an unknown report, or for a `sync-collection` of a resource that is not a folder, a
/// calendar or an address book; 403 `sync-traversal-supported` for the level `infinite`; 403 `valid-sync-token`; 400 for a bad depth,
/// level or body; the refusals of `calendar-query`, `calendar-multiget` and the principal reports; the refusals of the
/// reads.
pub async fn report(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { state, user, root, path, resource, .. } = *target;
    let request = xml_body(state, body).await?;
    if let Some(RequestBody::Other { root: name, raw }) = &request {
        match (name.ns.as_str(), name.local.as_str()) {
            (NS_CALDAV, "calendar-query") => return crate::caldav::query::calendar_query(target, headers, raw).await,
            (NS_CALDAV, "calendar-multiget") => return crate::caldav::multiget::calendar_multiget(target, headers, raw).await,
            (NS_CARDDAV, "addressbook-query") => return crate::carddav::query::addressbook_query(target, headers, raw).await,
            (NS_CARDDAV, "addressbook-multiget") => return crate::carddav::multiget::addressbook_multiget(target, headers, raw).await,
            (NS_DAV, "expand-property") => return crate::principal_reports::expand_property(target, raw).await,
            (NS_DAV, "principal-property-search") => return crate::principal_reports::principal_property_search(target, raw).await,
            (NS_DAV, "principal-search-property-set") => return crate::principal_reports::principal_search_property_set(target).await,
            _ => {}
        }
    }
    let Some(RequestBody::SyncCollection { token, level, limit, props }) = request else {
        return Err(match request {
            None => DavError::Status { status: 400, precondition: None, code: "dav_xml_invalid" },
            Some(_) => unsupported(),
        });
    };
    if let (Resource::Calendar(calendar), DavPath::Calendar { user: path_user, .. }) = (resource, path) {
        check_depth(headers)?;
        check_level(&level)?;
        let body = calendar_sync(target, calendar, path_user, token.as_deref(), limit, props).await?;
        return Ok(multistatus_close(body));
    }
    if let (Resource::Book(book), DavPath::Book { user: path_user, .. }) = (resource, path) {
        check_depth(headers)?;
        check_level(&level)?;
        let body = book_sync(target, book, path_user, token.as_deref(), limit, props).await?;
        return Ok(multistatus_close(body));
    }
    let (Resource::Folder(entry, row), DavPath::Files { user: path_user, entry: path_entry, names }) = (resource, path) else {
        return Err(unsupported());
    };
    check_depth(headers)?;
    check_level(&level)?;
    let Some(folder) = text_of(row, "id") else { return Err(crate::auth::server_error()) };
    let scope = SyncScope::of_folder(entry, folder);
    let (members, token, truncated) = sync_collection(state, user, entry, &scope, token.as_deref(), limit).await?;
    let request_props = PropRequest::Prop(props);
    let mut walker = Walker::default();
    let mut responses = Vec::with_capacity(members.len() + 1);
    for member in members {
        let (name, folder) = match &member {
            SyncMember::Changed { name, resource, .. } => (name.clone(), matches!(**resource, Resource::Folder(..))),
            SyncMember::Gone { name, folder, .. } => (name.clone(), *folder),
        };
        let mut child = names.clone();
        child.push(name);
        let member_path = DavPath::Files { user: path_user.clone(), entry: path_entry.clone(), names: child };
        let href = if folder { Href::collection(root, &member_path) } else { Href::of(root, &member_path) };
        match member {
            SyncMember::Changed { resource, .. } => {
                let propstats = prop_values(target, &member_path, &resource, &request_props, &mut walker).await?;
                if propstats.is_empty() {
                    responses.push(MsResponse::Status { href, status: 200, error: None });
                } else {
                    responses.push(MsResponse::Props { href, propstats });
                }
            }
            SyncMember::Gone { .. } => responses.push(MsResponse::Status { href, status: 404, error: None }),
        }
    }
    if truncated {
        // RFC 6578 section 3.6: a cut answer names the request URI with 507 and `number-of-matches-within-limits`.
        let href = Href::collection(root, path);
        responses.push(MsResponse::Status { href, status: 507, error: Some(Precondition::dav("number-of-matches-within-limits")) });
    }
    walker.report("REPORT", &crate::locks::lock_path(path));
    Ok(Multistatus { responses, sync_token: Some(token.to_uri()) }.to_response())
}
