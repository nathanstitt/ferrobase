//! The `addressbook-multiget` REPORT (spec 15; RFC 6352 8.7; plan dav-3 rulings 15, P6, P7, T9-A, FR-1; S1, S3, S6,
//! S16), as `calendar-multiget` (`caldav::multiget`, whose steps it shares): at most `maxMultigetHrefs` hrefs (403
//! `number-of-matches-within-limits`); an href names a card only when it is a card path of the user, the entry and the
//! book of the request, else it is 404 with no read, also for a card of another book that the user reads (S6); the
//! cards are read as the user, so a hidden, missing or soft-deleted card is 404 with the same bytes (S1, S3); each
//! response is made by `carddav::query::card_propstats` (the GET ETag, the `address-data` of the GET text); the answer
//! body is at most `maxAnswerBytes` (507). The `Depth` header is ignored (RFC 6352 8.7).

use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;

use super::address_data::address_data_of;
use super::query::{AnyAsked, CardAsked, check_version, split_address_data};
use crate::caldav::multiget::{hrefs_of, multiget_answer};
use crate::caldav::query::By;
use crate::error::DavError;
use crate::methods::Target;
use crate::object::ObjectEntry;
use crate::path::DavPath;
use crate::resolve::Resource;
use crate::xml::read::{PropRequest, parse_raw, prop_request_of};

/// The answer of an `addressbook-multiget` of the book of `target` (spec 15).
///
/// # Errors
/// 403 `supported-report` on another resource than a book; 403 `number-of-matches-within-limits` for more than
/// `maxMultigetHrefs` hrefs; 403 `supported-address-data` for a version that the entry does not serve; the refusals of
/// the body; 507 `number-of-matches-within-limits` (P6); 503 for a stopped read; 500 for a fault of the storage.
pub async fn addressbook_multiget(target: &Target<'_>, headers: &HeaderMap, raw: &str) -> Result<Response, DavError> {
    let (Resource::Book(book), DavPath::Book { user: path_user, entry: path_entry, parent: path_parent }) = (target.resource, target.path)
    else {
        return Err(crate::methods::report::unsupported());
    };
    let settings = &target.state.settings;
    let root = parse_raw(raw, settings.xml_limits())?;
    let hrefs = hrefs_of(&root, settings.max_multiget_hrefs)?;
    let data = address_data_of(&root)?;
    check_version(book, data.as_ref())?;
    let (props, data) = split_address_data(prop_request_of(&root).unwrap_or(PropRequest::Prop(Vec::new())), data);
    let objects = ObjectEntry::of_book(&book.entry);
    let data = Arc::new(data);
    let asked = AnyAsked::Book(CardAsked {
        by: By::Multiget,
        target,
        book,
        path_user,
        objects: &objects,
        filter: None,
        data: &data,
        props: &props,
    });
    multiget_answer(&asked, headers, [path_user, path_entry, path_parent], &hrefs).await
}
