//! The REPORTs of the principal (spec 13.2 REPORT row; plan rulings P2, P14; S1, S9, S17, S24): `expand-property`
//! (RFC 3253 3.8), `principal-property-search` (RFC 3744 9.4) and `principal-search-property-set` (RFC 3744 9.5). Each
//! is served on the principal of the asker only: another user's principal is 404 before the report runs (the resolver,
//! spec ruling 12), and another resource is 403 `supported-report`. The tree has no principal collection, so the
//! principal of the asker stands for it (`apply-to-principal-collection-set` is accepted and changes nothing).
//!
//! `expand-property`: the requested properties of the principal, and for each `DAV:href` value of a property with
//! inner `property` elements, a `response` with the inner properties of that resource, resolved as the asker with the
//! mapping of the request (S24). An href that the asker cannot resolve (another user's path, a `mailto:`, a missing
//! resource) is a `response` with 404. At most [`MAX_EXPAND_DEPTH`] levels and [`MAX_EXPAND_HREFS`] hrefs; more is 507
//! `number-of-matches-within-limits`.
//!
//! `principal-property-search`: the `users` rows are read through `as_user` (S1, S9) with `find_within` in pages of
//! [`crate::object::PAGE_ROWS`] rows, in id order, at most `maxTreeItems` rows. A read row holds only the fields that the field read
//! rules let the asker read, so a match never sees a hidden value. The match is "contains" with `i;unicode-casemap`
//! (`caldav::filter::text_matches`). A property whose column a field read rule hides from the asker is not searchable:
//! a search on it is 403 `dav_search_not_supported`, and `principal-search-property-set` does not list it. At most
//! [`MAX_SEARCH_RESULTS`] results: past them, and past `maxTreeItems` rows, the answer ends with a `response` 507 for
//! the request URI (RFC 3744 9.4). The href of a found user is not readable by PROPFIND (spec ruling 12).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use ferrobase_data::{Row, User, Value};
use ferrobase_packages::package_data::PackageData;

use crate::caldav::filter::{Collation, MAX_FILTER_ELEMENTS, MAX_TEXT_MATCH_BYTES, TextMatch, text_matches};
use crate::caldav::home::data_of;
use crate::caldav::query::{ANSWER_BYTES, Pages, response_of, too_many};
use crate::error::{DavError, Precondition};
use crate::methods::Target;
use crate::methods::copymove::url_path;
use crate::methods::lock::Walker;
use crate::methods::report::unsupported;
use crate::path::{DavPath, Href};
use crate::props::prop_values;
use crate::resolve::{Resource, blocking, read_error, resolve, text_of};
use crate::xml::names::{NS_CALDAV, NS_DAV, PropName};
use crate::xml::read::{Element, PropRequest, parse_raw, prop_request_of};
use crate::xml::write::{MsResponse, PROLOG, PropStat, PropValue, XML_CONTENT_TYPE, multistatus_close, multistatus_open, response_xml};

/// The most levels of `expand-property`: a `property` below this many `property` elements may not hold another.
pub const MAX_EXPAND_DEPTH: usize = 2;

/// The most hrefs that one `expand-property` expands.
pub const MAX_EXPAND_HREFS: usize = 100;

/// The most users that one `principal-property-search` gives (RFC 3744 9.4).
pub const MAX_SEARCH_RESULTS: usize = 100;

/// The collection of the users.
const USERS: &str = "users";

/// 400 for a body that is not a report of RFC 3253 or RFC 3744.
fn invalid_body() -> DavError {
    DavError::Status { status: 400, precondition: None, code: "dav_xml_invalid" }
}

/// 403 `dav_search_not_supported`: a property that the asker cannot search, or a match type other than "contains".
fn not_searchable() -> DavError {
    DavError::Status { status: 403, precondition: None, code: "dav_search_not_supported" }
}

/// 403: a search larger than the server serves (S17).
fn search_too_large() -> DavError {
    DavError::Status { status: 403, precondition: None, code: "dav_search_too_large" }
}

/// The answer body: one buffer of at most [`ANSWER_BYTES`], checked before each part is added (P6).
struct Answer {
    body: String,
}

impl Answer {
    fn new() -> Answer {
        Answer { body: multistatus_open() }
    }

    fn push(&mut self, part: &str) -> Result<(), DavError> {
        if self.body.len().saturating_add(part.len()) > ANSWER_BYTES {
            return Err(too_many());
        }
        self.body.push_str(part);
        Ok(())
    }
}

/// One requested property of `expand-property`, with the properties to give for each href of its value.
#[derive(Debug)]
struct Wanted {
    name: PropName,
    inner: Vec<Wanted>,
}

/// The `property` elements below `element`, at the level `depth`.
fn wanted_of(element: &Element, depth: usize) -> Result<Vec<Wanted>, DavError> {
    let mut out = Vec::new();
    for child in element.elements().filter(|child| child.name.ns == NS_DAV && child.name.local == "property") {
        let Some(local) = child.attr("name").filter(|name| !name.is_empty()) else { return Err(invalid_body()) };
        let ns = child.attr("namespace").unwrap_or(NS_DAV);
        let has_inner = child.elements().any(|inner| inner.name.ns == NS_DAV && inner.name.local == "property");
        let inner = match has_inner {
            true if depth >= MAX_EXPAND_DEPTH => return Err(too_many()),
            true => wanted_of(child, depth + 1)?,
            false => Vec::new(),
        };
        out.push(Wanted { name: PropName::new(ns, local), inner });
    }
    Ok(out)
}

/// The response part of `href` with only a status.
fn status_part(href: &str, status: u16) -> String {
    response_xml(&MsResponse::Status { href: href.to_string(), status, error: None })
}

/// The state of one `expand-property`: the request, the lock walker of `prop_values`, and the counts of its limits.
struct Expansion<'a> {
    target: &'a Target<'a>,
    walker: Walker,
    hrefs: usize,
    /// The bytes of the expanded parts: an upper bound of the answer (an inner part is also in its outer part).
    bytes: usize,
}

/// A future of [`Expansion`]: the levels call each other.
type Step<'s, T> = Pin<Box<dyn Future<Output = Result<T, DavError>> + Send + 's>>;

impl<'a> Expansion<'a> {
    /// The propstats of `wanted` on `resource` at `path`, with each href value of a property with inner properties
    /// expanded.
    fn propstats<'s>(&'s mut self, path: &'s DavPath, resource: &'s Resource, wanted: &'s [Wanted]) -> Step<'s, Vec<PropStat>> {
        Box::pin(async move {
            let names = wanted.iter().map(|item| item.name.clone()).collect();
            let mut propstats = prop_values(self.target, path, resource, &PropRequest::Prop(names), &mut self.walker).await?;
            for propstat in propstats.iter_mut().filter(|propstat| propstat.status == 200) {
                for (name, value) in &mut propstat.props {
                    let Some(item) = wanted.iter().find(|item| item.name == *name && !item.inner.is_empty()) else { continue };
                    let hrefs = match value {
                        PropValue::Href(href) => vec![href.clone()],
                        PropValue::Hrefs(hrefs) => hrefs.clone(),
                        _ => continue,
                    };
                    let mut xml = String::new();
                    for href in &hrefs {
                        xml.push_str(&self.expand_href(href, &item.inner).await?);
                    }
                    *value = PropValue::Xml(xml);
                }
            }
            Ok(propstats)
        })
    }

    /// The response part of `href` with the properties `inner`, as the asker resolves it; 404 when the asker cannot.
    fn expand_href<'s>(&'s mut self, href: &'s str, inner: &'s [Wanted]) -> Step<'s, String> {
        Box::pin(async move {
            self.hrefs += 1;
            if self.hrefs > MAX_EXPAND_HREFS {
                return Err(too_many());
            }
            let Target { state, user, mapping, .. } = *self.target;
            // The values are the paths of this package (no scheme), so no `Host` is compared.
            let part = match url_path(href, &HeaderMap::new(), &mapping.roots()) {
                Err(_) => status_part(href, 404),
                Ok(path) => match resolve(state, user, mapping, &path).await {
                    Ok(Resource::Missing { .. }) | Err(DavError::Status { status: 404, .. }) => status_part(href, 404),
                    Ok(resource) => {
                        let propstats = self.propstats(&path, &resource, inner).await?;
                        response_of(href.to_string(), propstats)
                    }
                    Err(error) => return Err(error),
                },
            };
            self.bytes = self.bytes.saturating_add(part.len());
            if self.bytes > ANSWER_BYTES {
                return Err(too_many());
            }
            Ok(part)
        })
    }
}

/// RFC 3253 3.8 `expand-property` on the principal of the asker: each requested property, and for each href value the
/// requested properties of that resource, to a depth of 2. An href that the asker cannot resolve is a `response` with 404.
///
/// # Errors
/// 403 `supported-report` on another resource than the principal; 400 for a bad body; 507
/// `number-of-matches-within-limits` past [`MAX_EXPAND_DEPTH`], [`MAX_EXPAND_HREFS`] or [`ANSWER_BYTES`]; 503 for a
/// stopped read; 500 for a fault of the storage.
pub async fn expand_property(target: &Target<'_>, raw: &str) -> Result<Response, DavError> {
    let Resource::Principal(_) = target.resource else { return Err(unsupported()) };
    let root = parse_raw(raw, target.state.settings.xml_limits())?;
    let wanted = wanted_of(&root, 0)?;
    let mut run = Expansion { target, walker: Walker::default(), hrefs: 0, bytes: 0 };
    let propstats = run.propstats(target.path, target.resource, &wanted).await?;
    let mut answer = Answer::new();
    answer.push(&response_of(Href::of(target.root, target.path), propstats))?;
    run.walker.report("REPORT", &crate::locks::lock_path(target.path));
    Ok(multistatus_close(answer.body))
}

/// A searchable property of a principal and its column of `users`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    /// `DAV:displayname`: `users.name`.
    Name,
    /// `C:calendar-user-address-set`: `mailto:` and `users.email`.
    Email,
}

impl Column {
    const ALL: [Column; 2] = [Column::Name, Column::Email];

    fn field(self) -> &'static str {
        match self {
            Column::Name => "name",
            Column::Email => "email",
        }
    }

    fn prop(self) -> PropName {
        match self {
            Column::Name => PropName::new(NS_DAV, "displayname"),
            Column::Email => PropName::new(NS_CALDAV, "calendar-user-address-set"),
        }
    }

    fn of(name: &PropName) -> Option<Column> {
        Column::ALL.into_iter().find(|column| column.prop() == *name)
    }

    /// The value of the property in `row`, as the asker reads it; `None` when the row has no value or hides it.
    fn value(self, row: &Row) -> Option<String> {
        let value = text_of(row, self.field())?;
        Some(match self {
            Column::Name => value.to_string(),
            Column::Email => format!("mailto:{value}"),
        })
    }
}

/// The columns that `user` can search: a column with no field read rule, or one whose rule is true for `user` on a row
/// of another user. The probe row holds only an empty `id`, so a rule that needs another value of the row reads it as
/// null and is not true: the column is then not searchable (fail closed). A rule that is true on the probe but hides
/// the value of a real row still hides it in the read, so the match never sees it.
fn searchable_in(data: &PackageData, user: &User) -> Result<Vec<Column>, DavError> {
    let Some(users) = data.collection_def(USERS).map_err(|error| read_error(&error))? else {
        tracing::error!(event = "dav_no_users", "the schema has no users collection");
        return Err(crate::auth::server_error());
    };
    let probe: Row = [("id".to_string(), Value::Text(String::new()))].into_iter().collect();
    Ok(Column::ALL
        .into_iter()
        .filter(|column| {
            users.fields.get(column.field()).is_some_and(|field| field.read.as_ref().is_none_or(|rule| rule.eval(&probe, user)))
        })
        .collect())
}

/// The searchable columns of the asker of `target`, with the data handle of the asker.
async fn searchable(target: &Target<'_>) -> Result<(PackageData, Vec<Column>), DavError> {
    let data = data_of(target.state, target.user)?;
    let (read, user) = (data.clone(), target.user.user());
    let columns = blocking(move || searchable_in(&read, &user)).await?;
    Ok((data, columns))
}

/// One `property-search`: a match of the text in one of the columns.
#[derive(Debug)]
struct Search {
    columns: Vec<Column>,
    text: TextMatch,
}

/// The `property-search` elements of `root`.
fn searches_of(root: &Element, searchable: &[Column]) -> Result<Vec<Search>, DavError> {
    let dav = |element: &&Element, local: &str| element.name.ns == NS_DAV && element.name.local == local;
    let mut out = Vec::new();
    for element in root.elements().filter(|element| dav(element, "property-search")) {
        if out.len() >= MAX_FILTER_ELEMENTS {
            return Err(search_too_large());
        }
        let prop = element.elements().find(|child| dav(child, "prop")).ok_or_else(invalid_body)?;
        let found = element.elements().find(|child| dav(child, "match")).ok_or_else(invalid_body)?;
        if !matches!(found.attr("match-type"), None | Some("contains")) {
            return Err(not_searchable());
        }
        let value = found.text();
        if value.len() > MAX_TEXT_MATCH_BYTES {
            return Err(search_too_large());
        }
        let mut columns = Vec::new();
        for name in prop.elements() {
            match Column::of(&name.name) {
                Some(column) if searchable.contains(&column) => columns.push(column),
                _ => return Err(not_searchable()),
            }
        }
        if columns.is_empty() {
            return Err(invalid_body());
        }
        out.push(Search { columns, text: TextMatch { value, collation: Collation::UnicodeCasemap, negate: false } });
    }
    if out.is_empty() {
        return Err(invalid_body());
    }
    Ok(out)
}

/// True when `row` matches `searches`: each of them (`allof`) or one of them (`anyof`). A search matches when one of
/// its columns holds its text.
fn row_matches(row: &Row, searches: &[Search], all_of: bool) -> bool {
    let one =
        |search: &Search| search.columns.iter().any(|column| column.value(row).is_some_and(|value| text_matches(&search.text, &value)));
    if all_of { searches.iter().all(one) } else { searches.iter().any(one) }
}

/// The propstats of the user `row` for `names`: `displayname`, `calendar-user-address-set` (when the asker reads the
/// email), `calendar-home-set` and `principal-URL` as hrefs; 404 for each other name.
fn user_propstats(target: &Target<'_>, id: &str, row: &Row, names: &[PropName]) -> Vec<PropStat> {
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for name in names {
        let value = match (name.ns.as_str(), name.local.as_str()) {
            (NS_DAV, "displayname") => Column::Name.value(row).map(PropValue::Text),
            (NS_CALDAV, "calendar-user-address-set") => Column::Email.value(row).map(|href| PropValue::Hrefs(vec![href])),
            (NS_CALDAV, "calendar-home-set") => Some(PropValue::Href(Href::of(target.root, &DavPath::CalHome { user: id.to_string() }))),
            (NS_DAV, "principal-URL") => Some(PropValue::Href(Href::of(target.root, &DavPath::Principal { user: id.to_string() }))),
            _ => None,
        };
        match value {
            Some(value) => found.push((name.clone(), value)),
            None => missing.push((name.clone(), PropValue::Empty)),
        }
    }
    let mut propstats = Vec::new();
    if !found.is_empty() {
        propstats.push(PropStat { status: 200, props: found, error: None });
    }
    if !missing.is_empty() {
        propstats.push(PropStat { status: 404, props: missing, error: None });
    }
    propstats
}

/// RFC 3744 9.4 `principal-property-search`: the users that the asker reads through `as_user` whose searched properties
/// match ("contains", `i;unicode-casemap`), with the requested properties; at most 100 results.
///
/// # Errors
/// 403 `supported-report` on another resource than the principal; 400 for a bad body; 403 `dav_search_not_supported`
/// for a property that the asker cannot search or another match type; 403 `dav_search_too_large` for a `match` over 1
/// KiB or more than 100 `property-search` elements (S17); 507 past [`ANSWER_BYTES`]; 503 for a stopped read; 500 for
/// a fault of the storage.
pub async fn principal_property_search(target: &Target<'_>, raw: &str) -> Result<Response, DavError> {
    let Resource::Principal(_) = target.resource else { return Err(unsupported()) };
    let root = parse_raw(raw, target.state.settings.xml_limits())?;
    let all_of = match root.attr("test") {
        None | Some("allof") => true,
        Some("anyof") => false,
        Some(_) => return Err(invalid_body()),
    };
    let (data, columns) = searchable(target).await?;
    let searches = Arc::new(searches_of(&root, &columns)?);
    let names = match prop_request_of(&root) {
        Some(PropRequest::Prop(names)) => names,
        _ => Vec::new(),
    };
    let max_rows = target.state.settings.max_tree_items;
    let mut answer = Answer::new();
    let (mut read, mut hits, mut cut) = (0usize, 0usize, false);
    let mut pages = Pages::all();
    'pages: while let Some(rows) = pages.next_in(&data, USERS, USERS).await? {
        if read >= max_rows {
            // A page after `maxTreeItems` rows: the read is cut when it holds a row.
            cut = !rows.is_empty();
            break;
        }
        let left = max_rows - read;
        cut = rows.len() > left;
        let page: Vec<Row> = rows.into_iter().take(left).collect();
        read += page.len();
        let search = Arc::clone(&searches);
        let matched = blocking(move || Ok(page.into_iter().filter(|row| row_matches(row, &search, all_of)).collect::<Vec<_>>())).await?;
        for row in matched {
            if hits == MAX_SEARCH_RESULTS {
                cut = true;
                break 'pages;
            }
            let Some(id) = text_of(&row, "id") else { continue };
            hits += 1;
            let href = Href::of(target.root, &DavPath::Principal { user: id.to_string() });
            answer.push(&response_of(href, user_propstats(target, id, &row, &names)))?;
        }
        if cut {
            break;
        }
    }
    if cut {
        // RFC 3744 9.4: a cut answer names the request URI with 507 and `number-of-matches-within-limits`.
        let href = Href::of(target.root, target.path);
        let error = Some(Precondition::dav("number-of-matches-within-limits"));
        answer.push(&response_xml(&MsResponse::Status { href, status: 507, error }))?;
    }
    Ok(multistatus_close(answer.body))
}

/// RFC 3744 9.5 `principal-search-property-set`: the properties that the asker can search.
///
/// # Errors
/// 403 `supported-report` on another resource than the principal; 503 for a stopped read; 500 for a fault of the
/// storage.
pub async fn principal_search_property_set(target: &Target<'_>) -> Result<Response, DavError> {
    let Resource::Principal(_) = target.resource else { return Err(unsupported()) };
    let (_, columns) = searchable(target).await?;
    let mut body = format!("{PROLOG}<D:principal-search-property-set xmlns:D=\"{NS_DAV}\" xmlns:C=\"{NS_CALDAV}\">");
    for column in columns {
        let (element, description) = match column {
            Column::Name => ("D:displayname", "Display name"),
            Column::Email => ("C:calendar-user-address-set", "Email address"),
        };
        body.push_str(&format!(
            "<D:principal-search-property><D:prop><{element}/></D:prop><D:description xml:lang=\"en\">{description}</D:description></D:principal-search-property>"
        ));
    }
    body.push_str("</D:principal-search-property-set>");
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(XML_CONTENT_TYPE));
    Ok(response)
}
