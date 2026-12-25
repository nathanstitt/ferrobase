//! The `calendar-multiget` REPORT (spec 14.2; RFC 4791 7.9; rulings 15, P6, P7; S1, S3, S6, S16, S24), and the steps
//! that `addressbook-multiget` shares with it (`carddav::multiget`; plan dav-4 Task 4).
//!
//! 1. A body with more than `maxMultigetHrefs` hrefs is 403 `number-of-matches-within-limits` (ruling 15).
//! 2. An href names an object of the collection of the request only when its path is an object path of the same user,
//!    entry and collection (the segment of the request path or the collection id). Another href is 404 with no read: an
//!    href that does not parse as a path below a root of `dav` (no 400), and an object path of another collection, also
//!    of an object that the user can read (S6).
//! 3. The hrefs are taken in groups of `PAGE_ROWS`. The rows of one group are read as the user (`as_user`, S1) with
//!    `find_within` in pages of `PAGE_ROWS` rows and `PAGE_BYTES` stored bytes (P7, S16): first the live rows whose
//!    `href` is one of the names, then for each name `<row id>.<extension>` that no `href` gave, the live row with that
//!    id and no `href` (spec 10.1, as a path read). A row that the rules hide is not read, so its href is 404 with the
//!    bytes of a missing or soft-deleted object (S3).
//! 4. Each response is made as the query makes it (`query::row_propstats` of a calendar: the GET text, `calendar-data`
//!    by `render`, the zones of each text, the expansion budget of the REPORT; `carddav::query::card_propstats` of a
//!    book). A readable row is never 404 (ruling T9-A): a text that does not parse, or whose times cannot be read, has
//!    the `warn` line of the query; its data is the GET text (with the GET ETag) when the request asks for no `expand`
//!    and no `limit-recurrence-set`, else a separate propstat with 500, and the other properties keep their 200. A row
//!    whose `read` hook fails has its `getetag`, `getcontentlength` and data in a 500 propstat with no value (final
//!    review A, I1); a row whose `read` hook refuses it is 404, as a hidden row.
//! 5. The answer body is one buffer of at most `maxAnswerBytes`; the responses of one group are kept until the group is
//!    written in the order of its hrefs, and they count against the same bound. Past it the REPORT is 507
//!    `number-of-matches-within-limits` (P6).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;
use ferrobase_data::{Expr, Scalar};

use super::calendar_data::data_request_of;
use super::query::{AnswerBody, Asked, Budget, By, Pages, live_in, response_of, split_data, too_many};
use crate::carddav::query::AnyAsked;
use crate::error::{DavError, Precondition};
use crate::methods::Target;
use crate::methods::copymove::url_path;
use crate::methods::lock::Walker;
use crate::object::{ObjectEntry, PAGE_ROWS};
use crate::parent::data_of;
use crate::path::DavPath;
use crate::resolve::Resource;
use crate::xml::names::NS_DAV;
use crate::xml::read::{Element, PropRequest, parse_raw, prop_request_of};
use crate::xml::write::{MsResponse, multistatus_close, response_xml};

/// 403 `number-of-matches-within-limits`: more hrefs than `maxMultigetHrefs` (ruling 15).
fn too_many_hrefs() -> DavError {
    DavError::Status {
        status: 403,
        precondition: Some(Precondition::dav("number-of-matches-within-limits")),
        code: "dav_multiget_too_large",
    }
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn texts(values: &BTreeSet<String>) -> Vec<Scalar> {
    values.iter().map(|value| Scalar::Text(value.clone())).collect()
}

/// The hrefs of the multiget body `root`, at most `most` (`maxMultigetHrefs`).
///
/// # Errors
/// 403 `number-of-matches-within-limits` for more hrefs (ruling 15).
pub(crate) fn hrefs_of(root: &Element, most: usize) -> Result<Vec<String>, DavError> {
    let hrefs: Vec<String> = root
        .elements()
        .filter(|child| child.name.ns == NS_DAV && child.name.local == "href")
        .map(|child| child.text().trim().to_string())
        .collect();
    if hrefs.len() > most {
        return Err(too_many_hrefs());
    }
    Ok(hrefs)
}

/// The answer of a `calendar-multiget` of the calendar of `target` (spec 14.2). The `Depth` header is ignored (RFC 4791
/// 7.9).
///
/// # Errors
/// 403 `supported-report` on another resource than a calendar; 403 `number-of-matches-within-limits` for more than
/// `maxMultigetHrefs` hrefs; the refusals of the body; 507 `number-of-matches-within-limits` (P6, ruling 13); 503 for a
/// stopped read; 500 for a fault of the storage.
pub async fn calendar_multiget(target: &Target<'_>, headers: &HeaderMap, raw: &str) -> Result<Response, DavError> {
    let (Resource::Calendar(calendar), DavPath::Calendar { user: path_user, entry: path_entry, parent: path_parent }) =
        (target.resource, target.path)
    else {
        return Err(crate::methods::report::unsupported());
    };
    let settings = &target.state.settings;
    let root = parse_raw(raw, settings.xml_limits())?;
    let hrefs = hrefs_of(&root, settings.max_multiget_hrefs)?;
    let (props, data) = split_data(prop_request_of(&root).unwrap_or(PropRequest::Prop(Vec::new())), data_request_of(&root)?);
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let data = Arc::new(data);
    let asked = AnyAsked::Calendar(Asked {
        by: By::Multiget,
        target,
        calendar,
        path_user,
        objects: &objects,
        filter: None,
        data: &data,
        props: &props,
        zone: calendar.zone(),
    });
    multiget_answer(&asked, headers, [path_user, path_entry, path_parent], &hrefs).await
}

/// The answer of a multiget of `hrefs` (spec 14.2, 15), with the rows of `asked`. `path` is the user, the entry and the
/// parent segment of the request path.
///
/// # Errors
/// 507 `number-of-matches-within-limits` (P6); 503 for a stopped read; 500 for a fault of the storage.
pub(crate) async fn multiget_answer(
    asked: &AnyAsked<'_>,
    headers: &HeaderMap,
    path: [&str; 3],
    hrefs: &[String],
) -> Result<Response, DavError> {
    let target = asked.target();
    let settings = &target.state.settings;
    let [path_user, path_entry, path_parent] = path;
    let scope = Scope { asked, headers, roots: target.mapping.roots(), path_user, path_entry, segments: [path_parent, asked.parent_id()] };
    let mut run = Run {
        budget: Budget::of(settings),
        walker: Walker::default(),
        body: AnswerBody::new(settings.max_answer_bytes),
        listed: Vec::new(),
    };
    for group in hrefs.chunks(PAGE_ROWS) {
        run.group(asked, &scope, group).await?;
    }
    run.walker.report("REPORT", &crate::locks::lock_path(target.path));
    crate::sync::note_listed(target.state, target.user, &asked.sync_scope(), run.listed).await;
    Ok(multistatus_close(run.body.into_string()))
}

/// The collection of the request, as the hrefs of the body must name it (S6).
struct Scope<'a> {
    asked: &'a AnyAsked<'a>,
    headers: &'a HeaderMap,
    roots: Vec<String>,
    path_user: &'a str,
    path_entry: &'a str,
    /// The segment of the request path, and the collection id.
    segments: [&'a str; 2],
}

impl Scope<'_> {
    /// The name of the object that `href` names in the collection of the request; `None` for an href that is no object
    /// path of this kind, user, entry and collection.
    fn name_in(&self, href: &str) -> Option<String> {
        let (user, entry, parent, name) = self.asked.object_parts(url_path(href, self.headers, &self.roots).ok()?)?;
        (user == self.path_user && entry == self.path_entry && self.segments.contains(&parent.as_str())).then_some(name)
    }
}

/// The state of one REPORT: the expansion budget, the lock walker, the answer body and its bound (`maxAnswerBytes`), and
/// the id and the name of each object that the answer gives (`crate::sync::note_listed`).
struct Run {
    budget: Budget,
    walker: Walker,
    body: AnswerBody,
    listed: Vec<(String, crate::sync::Known)>,
}

impl Run {
    /// Read the rows of one group of hrefs and add their responses to the body, in the order of the hrefs.
    async fn group(&mut self, asked: &AnyAsked<'_>, scope: &Scope<'_>, group: &[String]) -> Result<(), DavError> {
        let named: Vec<(&String, Option<String>)> = group.iter().map(|href| (href, scope.name_in(href))).collect();
        // The hrefs of each name (a name can come in more than one spelling).
        let mut wanted: BTreeMap<String, BTreeSet<&String>> = BTreeMap::new();
        for (href, name) in &named {
            if let Some(name) = name {
                wanted.entry(name.clone()).or_default().insert(*href);
            }
        }
        let mut found: BTreeMap<&String, String> = BTreeMap::new();
        let mut held = 0usize;
        if !wanted.is_empty() {
            let objects = asked.objects();
            let by_href = Expr::In(field(&objects.map.href), texts(&wanted.keys().cloned().collect()));
            let named_rows = self.rows(asked, by_href, &wanted, &mut found, &mut held).await?;
            // A name that no `href` gave: the row `<id>.<extension>` with no `href` (spec 10.1).
            let extension = format!(".{}", objects.codec.extension());
            let ids: BTreeSet<String> = wanted
                .keys()
                .filter(|name| !named_rows.contains(*name))
                .filter_map(|name| name.strip_suffix(&extension).map(str::to_string))
                .collect();
            if !ids.is_empty() {
                let by_id = Expr::And(vec![
                    Expr::In(field("id"), texts(&ids)),
                    Expr::Or(vec![
                        Expr::IsNull(field(&objects.map.href)),
                        Expr::Eq(field(&objects.map.href), Box::new(Expr::Value(Scalar::Text(String::new())))),
                    ]),
                ]);
                self.rows(asked, by_id, &wanted, &mut found, &mut held).await?;
            }
        }
        let mut left: BTreeMap<&String, usize> = BTreeMap::new();
        for href in group {
            *left.entry(href).or_default() += 1;
        }
        for href in group {
            let count = left.entry(href).or_default();
            *count = count.saturating_sub(1);
            let part = match (found.get(href), *count) {
                (Some(_), 0) => found.remove(href).unwrap_or_default(),
                (Some(part), _) => part.clone(),
                // Missing, hidden by the rules, soft-deleted or outside the collection: the same bytes (S3, S6).
                (None, _) => response_xml(&MsResponse::Status { href: href.clone(), status: 404, error: None }),
            };
            self.body.push(&part)?;
        }
        Ok(())
    }

    /// The responses of the live rows of the collection that match `filter`, read as the user, kept in `found` by href (a
    /// row whose name is not wanted is not kept). Gives the names of the rows read.
    async fn rows<'h>(
        &mut self,
        asked: &AnyAsked<'_>,
        filter: Expr,
        wanted: &BTreeMap<String, BTreeSet<&'h String>>,
        found: &mut BTreeMap<&'h String, String>,
        held: &mut usize,
    ) -> Result<BTreeSet<String>, DavError> {
        let (target, objects) = (asked.target(), asked.objects());
        let mut names = BTreeSet::new();
        let data = data_of(target.state, target.user)?;
        let mut pages = Pages::new(scope_filter(objects, asked.parent_id(), filter));
        while let Some(rows) = pages.next(&data, objects).await? {
            for row in rows {
                let name = objects.name_of(&row);
                let Some(hrefs) = wanted.get(&name) else { continue };
                if !names.insert(name.clone()) {
                    continue;
                }
                let path = asked.path_of(&row);
                let member = crate::resolve::text_of(&row, "id").map(|id| (id.to_string(), (name.clone(), false)));
                let Some(propstats) = asked.propstats(&path, row, &mut self.budget, &mut self.walker).await? else { continue };
                self.listed.extend(member);
                for href in hrefs {
                    let part = response_of((*href).clone(), propstats.clone());
                    *held = held.saturating_add(part.len());
                    // `body` holds only the earlier groups while `rows` runs, so `body + held` counts each byte once.
                    if !self.body.fits(*held) {
                        return Err(too_many());
                    }
                    found.insert(*href, part);
                }
            }
        }
        Ok(names)
    }
}

/// `filter` on the live rows of the collection `parent` (ruling P4, `query::live_in`).
fn scope_filter(objects: &ObjectEntry, parent: &str, filter: Expr) -> Expr {
    let mut terms = live_in(objects, parent);
    terms.push(filter);
    Expr::And(terms)
}
