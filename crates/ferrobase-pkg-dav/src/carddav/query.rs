//! The `addressbook-query` REPORT (spec 15; RFC 6352 8.6; rulings 9, 10, R-C1; plan dav-3 rulings P6, P7, T9-A, FR-1;
//! S1, S3, S6, S16), and the test of one card row that `addressbook-multiget` and the sync of a book share
//! (`card_propstats`).
//!
//! 1. The candidates are the live cards of the book, read as the user (`as_user`, S1) with `find_within` in pages of
//!    `PAGE_ROWS` rows and `PAGE_BYTES` stored bytes (P7). The data core has no text operator (B2, R-C1), so only an
//!    `equals` in `i;octet` on FN narrows the read, with the `fullName` column (`candidates`); each other filter reads
//!    each live card of the book. A query on EMAIL never reads the `email` column: it holds only the preferred email
//!    (ruling 9).
//! 2. Each candidate's text is the text that GET answers (`object_text`: the merged text when the web app changed the
//!    row, the built text when it made it). The parse, the filter and the `address-data` of a row run in
//!    `resolve::blocking` (S35). A query leaves out a text that does not parse, with one `warn` line that names the row
//!    id only.
//! 3. The answer body is at most `maxAnswerBytes` (507 `number-of-matches-within-limits` past it). With a `limit`
//!    (ruling 10), the answer holds the first `nresults` matches; when one more card matches, the 507 response of the
//!    request URI with `number-of-matches-within-limits` follows them (RFC 6352 8.6.1).

use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;
use ferrobase_data::{Expr, Row, Scalar};

use super::address_data::{AddressDataRequest, address_data_of, render_card, unsupported_address_data};
use super::filter::{CardFilter, CardPropFilter, Collation, MatchType, Test, card_filter_of, card_matches, limit_of};
use super::home::BookRef;
use super::index::parse_card;
use crate::caldav::query::{
    AnswerBody, Asked, Budget, By, Data, Pages, add_data, hook_failed_propstats, live_in, response_of, row_propstats, split_named,
};
use crate::error::{DavError, Precondition};
use crate::methods::Target;
use crate::methods::lock::Walker;
use crate::object::ObjectEntry;
use crate::object::get::object_text;
use crate::parent::data_of;
use crate::path::{DavPath, Href};
use crate::props::{Text, no_text_of_one, prop_values_with};
use crate::resolve::{Resource, blocking, text_of};
use crate::xml::names::{NS_CARDDAV, PropName};
use crate::xml::read::{PropRequest, parse_raw, prop_request_of};
use crate::xml::write::{MsResponse, PropStat, multistatus_close, multistatus_open, response_xml};

/// The name of the data property of a card response.
pub(crate) fn address_data_name() -> PropName {
    PropName::new(NS_CARDDAV, "address-data")
}

/// The properties of a CardDAV REPORT body and its `address-data` request (`None` when the body does not ask for it).
pub(crate) fn split_address_data(props: PropRequest, data: Option<AddressDataRequest>) -> (PropRequest, Option<AddressDataRequest>) {
    split_named(props, data, &address_data_name())
}

/// 403 `supported-address-data` when `data` asks for a vCard version that the entry of `book` does not serve.
pub(crate) fn check_version(book: &BookRef, data: Option<&AddressDataRequest>) -> Result<(), DavError> {
    match data.and_then(|request| request.version) {
        Some(version) if !book.entry.versions.contains(&version) => Err(unsupported_address_data()),
        _ => Ok(()),
    }
}

/// What each card row of a CardDAV REPORT needs of the request.
pub(crate) struct CardAsked<'a> {
    /// The REPORT.
    pub by: By,
    /// The request.
    pub target: &'a Target<'a>,
    /// The book of the request.
    pub book: &'a BookRef,
    /// The user of the path (the hrefs of the answer).
    pub path_user: &'a str,
    /// The objects of the book's entry.
    pub objects: &'a ObjectEntry,
    /// The filter; none (a multiget, a sync) matches each row.
    pub filter: Option<&'a Arc<CardFilter>>,
    /// The `address-data` request, when the body asks for it.
    pub data: &'a Arc<Option<AddressDataRequest>>,
    /// The other properties.
    pub props: &'a PropRequest,
}

impl CardAsked<'_> {
    /// The path of the card `name` in the book of the request, at the user of the path.
    pub(crate) fn path_named(&self, name: &str) -> DavPath {
        DavPath::Card {
            user: self.path_user.to_string(),
            entry: self.book.entry.name.clone(),
            parent: self.book.parent_id.clone(),
            href: name.to_string(),
        }
    }
}

/// The rows of a calendar REPORT or of a book REPORT: what the multiget and the sync of `dav-3` read for each kind.
pub(crate) enum AnyAsked<'a> {
    /// The objects of a calendar.
    Calendar(Asked<'a>),
    /// The cards of a book.
    Book(CardAsked<'a>),
}

impl AnyAsked<'_> {
    /// The request.
    pub(crate) fn target(&self) -> &Target<'_> {
        match self {
            AnyAsked::Calendar(asked) => asked.target,
            AnyAsked::Book(asked) => asked.target,
        }
    }

    /// The objects of the entry.
    pub(crate) fn objects(&self) -> &ObjectEntry {
        match self {
            AnyAsked::Calendar(asked) => asked.objects,
            AnyAsked::Book(asked) => asked.objects,
        }
    }

    /// The id of the parent row: the calendar or the book.
    pub(crate) fn parent_id(&self) -> &str {
        match self {
            AnyAsked::Calendar(asked) => &asked.calendar.parent_id,
            AnyAsked::Book(asked) => &asked.book.parent_id,
        }
    }

    /// The name of the data property: `calendar-data` or `address-data`.
    pub(crate) fn data_name(&self) -> PropName {
        match self {
            AnyAsked::Calendar(_) => PropName::new(crate::xml::names::NS_CALDAV, "calendar-data"),
            AnyAsked::Book(_) => address_data_name(),
        }
    }

    /// The path of the object `name` of the parent of the request, at the user of the path.
    pub(crate) fn path_named(&self, name: &str) -> DavPath {
        match self {
            AnyAsked::Calendar(asked) => DavPath::CalObject {
                user: asked.path_user.to_string(),
                entry: asked.calendar.entry.name.clone(),
                parent: asked.calendar.parent_id.clone(),
                href: name.to_string(),
            },
            AnyAsked::Book(asked) => asked.path_named(name),
        }
    }

    /// The path of the object `row`.
    pub(crate) fn path_of(&self, row: &Row) -> DavPath {
        self.path_named(&self.objects().name_of(row))
    }

    /// The object of `path` that a request names (an href of a multiget): its user, its entry, its parent segment and its
    /// name; `None` for a path of another kind.
    pub(crate) fn object_parts(&self, path: DavPath) -> Option<(String, String, String, String)> {
        match (self, path) {
            (AnyAsked::Calendar(_), DavPath::CalObject { user, entry, parent, href }) => Some((user, entry, parent, href)),
            (AnyAsked::Book(_), DavPath::Card { user, entry, parent, href }) => Some((user, entry, parent, href)),
            _ => None,
        }
    }

    /// The propstats of one row at `path`, or `None` when it has no response (`caldav::query::row_propstats`,
    /// [`card_propstats`]).
    ///
    /// # Errors
    /// As those functions.
    pub(crate) async fn propstats(
        &self,
        path: &DavPath,
        row: Row,
        budget: &mut Budget,
        walker: &mut Walker,
    ) -> Result<Option<Vec<PropStat>>, DavError> {
        match self {
            AnyAsked::Calendar(asked) => row_propstats(asked, path, row, budget, walker).await,
            AnyAsked::Book(asked) => card_propstats(asked, path, row, walker).await,
        }
    }
}

/// What the test of one card text gives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tested {
    /// The text does not match.
    No,
    /// The text matches; the `address-data` when the request asks for it.
    Yes(Option<String>),
    /// The text does not parse.
    Unreadable,
}

/// The test of one card text: the parse, the filter and the `address-data`. No filter (a multiget, a sync) matches each
/// text; with no `address-data` either, or with an `address-data` of the whole text in its own version, the text is not
/// parsed.
fn test_card(bytes: &[u8], filter: Option<&CardFilter>, data: Option<&AddressDataRequest>) -> Tested {
    if filter.is_none() && data.is_none() {
        return Tested::Yes(None);
    }
    let Ok(text) = std::str::from_utf8(bytes) else { return Tested::Unreadable };
    if filter.is_none() && data.is_some_and(|request| *request == AddressDataRequest::default()) {
        return Tested::Yes(Some(text.to_string()));
    }
    let Ok(card) = parse_card(text) else { return Tested::Unreadable };
    if filter.is_some_and(|filter| !card_matches(&card, filter)) {
        return Tested::No;
    }
    Tested::Yes(data.map(|request| render_card(text, &card, request)))
}

/// The propstats of one card row at `path`, or `None` when it does not match or has no text (as `row_propstats` of a
/// calendar). A text that does not parse has its `warn` line; a query leaves it out, a multiget or a sync answers it
/// with its GET text as `address-data` (ruling T9-A). A `read` hook that refuses the row hides it (`None`). A `read` hook
/// that fails is a fault (FR-1): a sync fails with it (500, no new token); a multiget answers the row with `getetag`,
/// `getcontentlength` and `address-data` in a 500 propstat; a query leaves the row out with a `warn` line
/// `dav_read_hook_failed`. The `getetag` is the ETag of the GET text, also for a selected or converted `address-data`
/// (O1). The row is dropped when its propstats are made.
///
/// # Errors
/// The faults of the reads; in a sync, the fault of a `read` hook.
pub(crate) async fn card_propstats(
    asked: &CardAsked<'_>,
    path: &DavPath,
    mut row: Row,
    walker: &mut Walker,
) -> Result<Option<Vec<PropStat>>, DavError> {
    let CardAsked { by, target, book, objects, filter, data, props, .. } = *asked;
    let id = text_of(&row, "id").unwrap_or_default().to_string();
    let text = match object_text(target.state, target.user, target.mapping, objects, None, &row).await {
        Ok(text) => text,
        Err(error @ DavError::HookFailed { .. }) => match by {
            By::Sync => return Err(error),
            By::Multiget => {
                row.remove(&objects.map.raw);
                let resource = Resource::Card(Box::new(book.clone()), row);
                let data_name = data.is_some().then(address_data_name);
                return hook_failed_propstats(target, path, &resource, props, data_name, walker).await.map(Some);
            }
            By::Query => {
                tracing::warn!(event = "dav_read_hook_failed", entry = %objects.name, row = %id, "the read hook of a row failed: the query leaves it out");
                return Ok(None);
            }
        },
        // A text that this one card cannot give (a refusing `read` hook; a row that went away): it has its own log line.
        Err(error) if no_text_of_one(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    row.remove(&objects.map.raw);
    let (filter, data) = (filter.cloned(), data.clone());
    let (etag, length, bytes) = (text.etag, text.bytes.len(), text.bytes);
    let (tested, bytes) = blocking(move || {
        let tested = test_card(&bytes, filter.as_deref(), data.as_ref().as_ref());
        Ok((tested, bytes))
    })
    .await?;
    let address_data = match tested {
        Tested::No => return Ok(None),
        Tested::Unreadable if by == By::Query => {
            tracing::warn!(event = "dav_text_unreadable", entry = %objects.name, row = %id, "a stored text does not parse: the query leaves it out");
            return Ok(None);
        }
        // A multiget names the row and a sync knows it, so the row is never 404 (ruling T9-A).
        Tested::Unreadable => {
            tracing::warn!(event = "dav_text_unreadable", entry = %objects.name, row = %id, "a stored text does not parse: the answer gives its GET text");
            match (asked.data.is_some(), String::from_utf8(bytes)) {
                (false, _) => Data::None,
                (true, Ok(text)) => Data::Text(text),
                (true, Err(_)) => Data::Failed,
            }
        }
        Tested::Yes(Some(text)) => Data::Text(text),
        Tested::Yes(None) => Data::None,
    };
    let resource = Resource::Card(Box::new(book.clone()), row);
    let mut propstats = prop_values_with(target, path, &resource, props, walker, Text::Known(etag, length)).await?;
    add_data(&mut propstats, address_data_name(), address_data);
    Ok(Some(propstats))
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn text(value: &str) -> Box<Expr> {
    Box::new(Expr::Value(Scalar::Text(value.to_string())))
}

/// The value of an `equals` in `i;octet` on FN that each match of `filter` must hold (R-C1), when there is one: the
/// filter is that one `prop-filter`, or an `allof` that holds it; and in the `prop-filter` the `text-match` is the only
/// condition, or one of an `allof`.
fn fn_equals(filter: &CardFilter) -> Option<&str> {
    let required: &[CardPropFilter] = match (filter.test, filter.props.as_slice()) {
        (Test::AllOf, props) => props,
        (Test::AnyOf, [only]) => std::slice::from_ref(only),
        (Test::AnyOf, _) => &[],
    };
    required.iter().filter(|prop| prop.name == "FN" && !prop.is_not_defined).find_map(|prop| {
        let alone = prop.texts.len() == 1 && prop.params.is_empty();
        if prop.test != Test::AllOf && !alone {
            return None;
        }
        prop.texts
            .iter()
            .find(|text| text.match_type == MatchType::Equals && text.collation == Collation::Octet && !text.negate)
            .map(|text| text.value.as_str())
    })
}

/// The candidate filter of R-C1 for `filter`: the live cards of the book; for an `equals` in `i;octet` on FN, when the
/// entry maps `fullName`, also the cards whose `fullName` is that value, or whose GET text does not come from the column
/// alone: a `fullName` that is null (a built card takes its FN from the given and family names) or a card with no raw
/// text (the `read` hook can give a built card another FN). The filter is a superset: the exact test decides.
fn candidates(objects: &ObjectEntry, parent: &str, filter: &CardFilter) -> Expr {
    let mut terms = live_in(objects, parent);
    if let (Some(value), Some(column)) = (fn_equals(filter), objects.map.index.get("fullName")) {
        let raw = &objects.map.raw;
        terms.push(Expr::Or(vec![
            Expr::Eq(field(column), text(value)),
            Expr::IsNull(field(column)),
            Expr::IsNull(field(raw)),
            Expr::Eq(field(raw), text("")),
        ]));
    }
    Expr::And(terms)
}

/// The parts of an `addressbook-query` body.
struct QueryBody {
    props: PropRequest,
    filter: CardFilter,
    data: Option<AddressDataRequest>,
    limit: Option<usize>,
}

/// The parts of the `addressbook-query` body `raw`.
fn query_body(raw: &str, limits: crate::xml::XmlLimits) -> Result<QueryBody, DavError> {
    let root = parse_raw(raw, limits)?;
    let filter = card_filter_of(&root)?;
    let data = address_data_of(&root)?;
    let limit = limit_of(&root)?;
    let props = prop_request_of(&root).unwrap_or(PropRequest::Prop(Vec::new()));
    Ok(QueryBody { props, filter, data, limit })
}

/// The answer of an `addressbook-query` of the book of `target` (spec 15). `Depth: 1` (or `infinity`) queries the cards
/// of the book; `Depth: 0`, or none (RFC 3253), queries the book itself, which is no card: an empty answer.
///
/// # Errors
/// 403 `supported-report` on another resource than a book; the refusals of the body (S3, S6); 403
/// `supported-address-data` for a version that the entry does not serve; 507 `number-of-matches-within-limits` past
/// `maxAnswerBytes`; 503 for a stopped read; 500 for a fault of the storage.
pub async fn addressbook_query(target: &Target<'_>, headers: &HeaderMap, raw: &str) -> Result<Response, DavError> {
    let (Resource::Book(book), DavPath::Book { user: path_user, .. }) = (target.resource, target.path) else {
        return Err(crate::methods::report::unsupported());
    };
    let (raw, limits) = (raw.to_string(), target.state.settings.xml_limits());
    let body = blocking(move || query_body(&raw, limits)).await?;
    check_version(book, body.data.as_ref())?;
    match headers.get("depth").map(|value| value.to_str().map(str::trim)) {
        None | Some(Ok("0")) => {
            // A client that leaves out Depth sees an empty book: this line tells why.
            tracing::debug!(event = "dav_query_depth_0", "an addressbook-query with Depth 0 queries the book itself: no card");
            return Ok(multistatus_close(multistatus_open()));
        }
        Some(Ok("1" | "infinity")) => {}
        _ => return Err(DavError::Status { status: 400, precondition: None, code: "dav_depth_invalid" }),
    }
    let body = query_body_xml(target, book, path_user, body).await?;
    Ok(multistatus_close(body))
}

/// The multistatus body (with no end tag) of the cards of `book` that match `body`, at most `maxAnswerBytes`.
async fn query_body_xml(target: &Target<'_>, book: &BookRef, path_user: &str, body: QueryBody) -> Result<String, DavError> {
    let Target { state, user, root, path, .. } = *target;
    let objects = ObjectEntry::of_book(&book.entry);
    let QueryBody { props, filter, data, limit } = body;
    let (props, data) = split_address_data(props, data);
    let (filter, data) = (Arc::new(filter), Arc::new(data));
    let data_handle = data_of(state, user)?;
    let mut walker = Walker::default();
    let mut parts = AnswerBody::new(state.settings.max_answer_bytes);
    // RFC 6352 8.6.1: more matches than the limit give the request URI with 507 after the first `nresults`.
    let error = Some(Precondition::dav("number-of-matches-within-limits"));
    let cut_part = response_xml(&MsResponse::Status { href: Href::collection(root, path), status: 507, error });
    if limit.is_some() {
        parts.reserve(cut_part.len());
    }
    let asked = CardAsked { by: By::Query, target, book, path_user, objects: &objects, filter: Some(&filter), data: &data, props: &props };
    let mut count = 0usize;
    let mut pages = Pages::new(candidates(&objects, &book.parent_id, &filter));
    'pages: while let Some(rows) = pages.next(&data_handle, &objects).await? {
        for row in rows {
            let path = asked.path_named(&objects.name_of(&row));
            let Some(propstats) = card_propstats(&asked, &path, row, &mut walker).await? else { continue };
            if limit.is_some_and(|limit| count >= limit) {
                parts.push_reserved(&cut_part);
                break 'pages;
            }
            parts.push(&response_of(Href::of(root, &path), propstats))?;
            count += 1;
        }
    }
    walker.report("REPORT", &crate::locks::lock_path(path));
    Ok(parts.into_string())
}
