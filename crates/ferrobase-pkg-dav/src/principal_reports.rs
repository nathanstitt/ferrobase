//! The REPORTs of the principal (spec 13.2 REPORT row; plan rulings P2, P14; S1, S9, S17, S24): `expand-property`
//! (RFC 3253 3.8), `principal-property-search` (RFC 3744 9.4) and `principal-search-property-set` (RFC 3744 9.5). Each
//! is served on the principal collection `/dav/principals/` and on the principal of the asker (ruling T9b-A): another
//! user's principal is 404 before the report runs (the resolver, spec ruling 12), and another resource is 403
//! `supported-report`. `apply-to-principal-collection-set` is accepted and changes nothing: there is one collection.
//!
//! `expand-property`: the requested properties of the principal, and for each `DAV:href` value of a property with
//! inner `property` elements, a `response` with the inner properties of that resource, resolved as the asker with the
//! mapping of the request (S24). An href that the asker cannot resolve (another user's path, a `mailto:`, a missing
//! resource) is a `response` with 404. At most [`MAX_EXPAND_DEPTH`] levels and [`MAX_EXPAND_HREFS`] hrefs; more is 507
//! `number-of-matches-within-limits`.
//!
//! `principal-property-search`: the `users` rows are read through `as_user` (S1, S9) with `find_within` in pages of
//! [`crate::object::PAGE_ROWS`] rows, in id order, at most `maxTreeItems` rows. A read row holds only the fields that the field read
//! rules let the asker read, so a match never sees a hidden value. The match has the `match-type` of the request
//! (`contains` when none) with `i;unicode-casemap` (`caldav::filter::text_matches`; ruling T9b-B). The searchable
//! properties are `displayname`, `CS:first-name` and `CS:last-name` (`users.name`), and `C:calendar-user-address-set`
//! and `CS:email-address-set` (`users.email`). A property whose column a field read rule hides from the asker is not
//! searchable: `principal-search-property-set` does not list it; under `allof` a search on it is 403
//! `dav_search_not_supported`, under `anyof` that clause matches no row. An unknown property matches no row. At most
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

use crate::caldav::filter::{Collation, MAX_FILTER_ELEMENTS, MAX_TEXT_MATCH_BYTES, MatchType, TextMatch, text_matches};
use crate::caldav::home::data_of;
use crate::caldav::query::{Pages, response_of, too_many};
use crate::error::{DavError, Precondition};
use crate::methods::Target;
use crate::methods::copymove::url_path;
use crate::methods::lock::Walker;
use crate::methods::report::unsupported;
use crate::path::{DavPath, Href};
use crate::props::prop_values;
use crate::resolve::{Resource, blocking, read_error, resolve, text_of};
use crate::xml::names::{NS_CALDAV, NS_CALSERVER, NS_DAV, PropName};
use crate::xml::read::{Element, PropRequest, parse_raw, prop_request_of};
use crate::xml::text::esc;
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

/// The answer body: one buffer of at most `maxAnswerBytes`, checked before each part is added (P6).
struct Answer {
    body: String,
    limit: usize,
}

impl Answer {
    fn new(target: &Target<'_>) -> Answer {
        Answer { body: multistatus_open(), limit: target.state.settings.max_answer_bytes }
    }

    fn push(&mut self, part: &str) -> Result<(), DavError> {
        if self.body.len().saturating_add(part.len()) > self.limit {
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

/// 403 `supported-report` unless the resource is the principal of the asker or the principal collection (ruling T9b-A).
fn check_target(target: &Target<'_>) -> Result<(), DavError> {
    match target.resource {
        Resource::Principal(_) | Resource::Principals => Ok(()),
        _ => Err(unsupported()),
    }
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
    /// The bytes of the expanded parts: an upper bound of the answer. An inner part is also in its outer part, so with
    /// [`MAX_EXPAND_DEPTH`] 2 a byte counts at most three times, and an answer near `maxAnswerBytes` can get 507 early.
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
                    // Each refusal of the href (4xx) is 404, as for a missing resource; a stopped read or a fault (503,
                    // 500) fails the report.
                    Ok(Resource::Missing { .. }) | Err(DavError::Status { status: 400..=499, .. }) => status_part(href, 404),
                    Ok(resource) => {
                        let propstats = self.propstats(&path, &resource, inner).await?;
                        response_of(href.to_string(), propstats)
                    }
                    Err(error) => return Err(error),
                },
            };
            self.bytes = self.bytes.saturating_add(part.len());
            if self.bytes > self.target.state.settings.max_answer_bytes {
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
/// `number-of-matches-within-limits` past [`MAX_EXPAND_DEPTH`], [`MAX_EXPAND_HREFS`] or `maxAnswerBytes`; 503 for a
/// stopped read; 500 for a fault of the storage.
pub async fn expand_property(target: &Target<'_>, raw: &str) -> Result<Response, DavError> {
    check_target(target)?;
    let root = parse_raw(raw, target.state.settings.xml_limits())?;
    let wanted = wanted_of(&root, 0)?;
    let mut run = Expansion { target, walker: Walker::default(), hrefs: 0, bytes: 0 };
    let propstats = run.propstats(target.path, target.resource, &wanted).await?;
    let mut answer = Answer::new(target);
    answer.push(&response_of(Href::of(target.root, target.path), propstats))?;
    run.walker.report("REPORT", &crate::locks::lock_path(target.path));
    Ok(multistatus_close(answer.body))
}

/// A column of `users` that a searchable property reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    /// `users.name`.
    Name,
    /// `users.email`.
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
}

/// A searchable property of a principal (RFC 3744 9.5; the CalendarServer names that Apple Calendar searches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Searched {
    /// `DAV:displayname`: `users.name`.
    DisplayName,
    /// `C:calendar-user-address-set`: `mailto:` and `users.email`.
    AddressSet,
    /// `CS:email-address-set`: `users.email`.
    EmailSet,
    /// `CS:first-name`: `users.name` (the schema has one name field).
    FirstName,
    /// `CS:last-name`: `users.name`.
    LastName,
}

impl Searched {
    const ALL: [Searched; 5] = [Searched::DisplayName, Searched::AddressSet, Searched::EmailSet, Searched::FirstName, Searched::LastName];

    fn column(self) -> Column {
        match self {
            Searched::DisplayName | Searched::FirstName | Searched::LastName => Column::Name,
            Searched::AddressSet | Searched::EmailSet => Column::Email,
        }
    }

    /// The namespace, its prefix in an answer, and the local name.
    fn name(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Searched::DisplayName => (NS_DAV, "D", "displayname"),
            Searched::AddressSet => (NS_CALDAV, "C", "calendar-user-address-set"),
            Searched::EmailSet => (NS_CALSERVER, "CS", "email-address-set"),
            Searched::FirstName => (NS_CALSERVER, "CS", "first-name"),
            Searched::LastName => (NS_CALSERVER, "CS", "last-name"),
        }
    }

    fn description(self) -> &'static str {
        match self {
            Searched::DisplayName => "Display name",
            Searched::AddressSet => "Calendar user address",
            Searched::EmailSet => "Email address",
            Searched::FirstName => "First name",
            Searched::LastName => "Last name",
        }
    }

    fn of(name: &PropName) -> Option<Searched> {
        Searched::ALL.into_iter().find(|searched| {
            let (ns, _, local) = searched.name();
            name.ns == ns && name.local == local
        })
    }

    /// The value of the property in `row`, as the asker reads it; `None` when the row has no value or hides it.
    fn value(self, row: &Row) -> Option<String> {
        let value = text_of(row, self.column().field())?;
        Some(match self {
            Searched::AddressSet => format!("mailto:{value}"),
            _ => value.to_string(),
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

/// One `property-search`: a match of the text in one of the properties. No property matches no row.
#[derive(Debug)]
struct Search {
    props: Vec<Searched>,
    text: TextMatch,
}

/// The searches of a body. `impossible` is true when an `allof` search names a property that the server does not
/// search: no row can match it.
#[derive(Debug)]
struct Searches {
    list: Vec<Search>,
    all_of: bool,
    impossible: bool,
}

/// The `property-search` elements of `root`, with `test` (`all_of`). A property that the server does not search gives
/// no match: under `anyof` that clause matches no row, under `allof` no row matches. A property whose column a field
/// read rule hides from the asker is 403 under `allof` (P14); under `anyof` that clause matches no row, so a row is
/// never found by a hidden value.
fn searches_of(root: &Element, searchable: &[Column], all_of: bool) -> Result<Searches, DavError> {
    let dav = |element: &&Element, local: &str| element.name.ns == NS_DAV && element.name.local == local;
    let (mut list, mut impossible, mut elements) = (Vec::new(), false, 0usize);
    for element in root.elements().filter(|element| dav(element, "property-search")) {
        let prop = element.elements().find(|child| dav(child, "prop")).ok_or_else(invalid_body)?;
        // Each `property-search` and each property in it count against the limit of the filter elements (S17).
        elements = elements.saturating_add(1).saturating_add(prop.elements().count());
        if elements > MAX_FILTER_ELEMENTS {
            return Err(search_too_large());
        }
        let found = element.elements().find(|child| dav(child, "match")).ok_or_else(invalid_body)?;
        let match_type = MatchType::of(found.attr("match-type")).ok_or_else(not_searchable)?;
        let value = found.text();
        if value.len() > MAX_TEXT_MATCH_BYTES {
            return Err(search_too_large());
        }
        let mut props = Vec::new();
        for name in prop.elements() {
            match Searched::of(&name.name) {
                Some(searched) if searchable.contains(&searched.column()) => props.push(searched),
                Some(_) if all_of => return Err(not_searchable()),
                Some(_) => {}
                None => impossible = impossible || all_of,
            }
        }
        let text = TextMatch { value, collation: Collation::UnicodeCasemap, match_type, negate: false };
        list.push(Search { props, text });
    }
    if list.is_empty() {
        return Err(invalid_body());
    }
    Ok(Searches { list, all_of, impossible })
}

/// True when the value of `searched` in `row` matches `text`. The schema has one name field, so `CS:first-name` and
/// `CS:last-name` with `starts-with` or `equals` match each word of the name (`Smi` finds `John Smith`); each other
/// property and match type compares the whole value.
fn value_matches(searched: Searched, text: &TextMatch, row: &Row) -> bool {
    let Some(value) = searched.value(row) else { return false };
    let by_word = matches!(searched, Searched::FirstName | Searched::LastName)
        && matches!(text.match_type, MatchType::StartsWith | MatchType::Equals);
    if by_word { value.split_whitespace().any(|word| text_matches(text, word)) } else { text_matches(text, &value) }
}

/// True when `row` matches `searches`: each of them (`allof`) or one of them (`anyof`). A search matches when one of
/// its properties matches its text.
fn row_matches(row: &Row, searches: &Searches) -> bool {
    let one = |search: &Search| search.props.iter().any(|searched| value_matches(*searched, &search.text, row));
    if searches.impossible {
        return false;
    }
    if searches.all_of { searches.list.iter().all(one) } else { searches.list.iter().any(one) }
}

/// The propstats of the user `row` for `names`: the searchable properties (each only when the asker reads its column;
/// `CS:first-name` and `CS:last-name` give the full name, because the schema has one name field), `calendar-home-set`
/// and `principal-URL` as hrefs; 404 for each other name.
fn user_propstats(target: &Target<'_>, id: &str, row: &Row, names: &[PropName]) -> Vec<PropStat> {
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for name in names {
        let value = match (Searched::of(name), name.ns.as_str(), name.local.as_str()) {
            (Some(Searched::AddressSet), ..) => Searched::AddressSet.value(row).map(|href| PropValue::Hrefs(vec![href])),
            // CalendarServer gives each address in a `CS:email-address` element.
            (Some(Searched::EmailSet), ..) => {
                Searched::EmailSet.value(row).map(|email| PropValue::Xml(format!("<CS:email-address>{}</CS:email-address>", esc(&email))))
            }
            (Some(searched), ..) => searched.value(row).map(PropValue::Text),
            (None, NS_CALDAV, "calendar-home-set") => {
                Some(PropValue::Href(Href::of(target.root, &DavPath::CalHome { user: id.to_string() })))
            }
            (None, NS_DAV, "principal-URL") => Some(PropValue::Href(Href::of(target.root, &DavPath::Principal { user: id.to_string() }))),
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
/// 403 `supported-report` on another resource than the principal or the principal collection; 400 for a bad body; 403
/// `dav_search_not_supported` for an unknown match type, or under `allof` for a property whose column the asker cannot
/// read; 403 `dav_search_too_large` for a `match` over 1 KiB or more than 100 `property-search` and property elements
/// (S17); 507 past `maxAnswerBytes`; 503 for a stopped read; 500 for a fault of the storage.
pub async fn principal_property_search(target: &Target<'_>, raw: &str) -> Result<Response, DavError> {
    check_target(target)?;
    let root = parse_raw(raw, target.state.settings.xml_limits())?;
    let all_of = match root.attr("test") {
        None | Some("allof") => true,
        Some("anyof") => false,
        Some(_) => return Err(invalid_body()),
    };
    let (data, columns) = searchable(target).await?;
    let searches = Arc::new(searches_of(&root, &columns, all_of)?);
    let names = match prop_request_of(&root) {
        Some(PropRequest::Prop(names)) => names,
        _ => Vec::new(),
    };
    let max_rows = target.state.settings.max_tree_items;
    let mut answer = Answer::new(target);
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
        let matched = blocking(move || Ok(page.into_iter().filter(|row| row_matches(row, &search)).collect::<Vec<_>>())).await?;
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
    check_target(target)?;
    let (_, columns) = searchable(target).await?;
    let mut body =
        format!("{PROLOG}<D:principal-search-property-set xmlns:D=\"{NS_DAV}\" xmlns:C=\"{NS_CALDAV}\" xmlns:CS=\"{NS_CALSERVER}\">");
    for searched in Searched::ALL.into_iter().filter(|searched| columns.contains(&searched.column())) {
        let ((_, prefix, local), description) = (searched.name(), searched.description());
        body.push_str(&format!(
            "<D:principal-search-property><D:prop><{prefix}:{local}/></D:prop><D:description xml:lang=\"en\">{description}</D:description></D:principal-search-property>"
        ));
    }
    body.push_str("</D:principal-search-property-set>");
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(XML_CONTENT_TYPE));
    Ok(response)
}
