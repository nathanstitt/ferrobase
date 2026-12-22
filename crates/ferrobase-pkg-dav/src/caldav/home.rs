//! The calendar home and its calendars (spec 10.1, 12, 14.1; plan rulings 10 and 11; dav-2 ruling 23). Each read is a
//! call of the act-as-user handle in `resolve::blocking`, so a calendar that the read rule hides is missing, the same as
//! a calendar that does not exist. A calendar is in the home of its owner and of each user that a members row names;
//! a soft-deleted calendar is in no home.

use std::num::NonZeroU64;
use std::sync::Arc;

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataError, PackageData};

use crate::auth::server_error;
use crate::caldav::entry::CalendarEntryTyped;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::mapping::Mapping;
use crate::object::{ObjectEntry, object_named};
use crate::path::DavPath;
use crate::resolve::{Resource, blocking, read_error, text_of};
use crate::state::DavState;

/// The most rows of one page of a read of the home (plan ruling P7).
const PAGE_ROWS: usize = 50;

/// The most stored bytes of one page of a read of the home (plan ruling P7): 64 MiB.
const PAGE_BYTES: u64 = 64 * 1024 * 1024;

/// One calendar of the home of a user.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarRef {
    /// The entry of the calendar.
    pub entry: Arc<CalendarEntryTyped>,
    /// The id of the parent row.
    pub parent_id: String,
    /// The parent row, as the user reads it.
    pub row: Row,
    /// True when the user cannot make an object in the calendar: the probe of plan ruling 10 is refused.
    pub read_only: bool,
}

impl CalendarRef {
    /// True when the user of the home owns the calendar.
    #[must_use]
    pub fn is_owned_by(&self, user: &str) -> bool {
        text_of(&self.row, &self.entry.parent.owner) == Some(user)
    }

    /// The key of the calendar in `_dav_props` (spec 13.5): `<entry>:<row id>`.
    #[must_use]
    pub fn props_key(&self) -> String {
        format!("{}:{}", self.entry.name, self.parent_id)
    }

    /// The zone of the `timezone` column: the zone of a floating time (spec 14.5). `None` for no column, no value or a
    /// name that is no IANA zone (UTC).
    #[must_use]
    pub fn zone(&self) -> Option<chrono_tz::Tz> {
        let column = self.entry.parent.timezone.as_ref()?;
        text_of(&self.row, column)?.parse().ok()
    }
}

fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

fn eq(name: &str, text: &str) -> Expr {
    Expr::Eq(field(name), Box::new(Expr::Value(Scalar::Text(text.to_string()))))
}

fn after(id: &str) -> Expr {
    Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(id.to_string()))))
}

fn by_id() -> [OrderTerm; 1] {
    [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }]
}

/// The answer of a check: `NotFound` (no row, or a row that the user cannot read) is `false`.
pub(crate) fn checked(answer: Result<bool, DataError>) -> Result<bool, DavError> {
    match answer {
        Ok(holds) => Ok(holds),
        Err(DataError::NotFound) => Ok(false),
        Err(error) => Err(read_error(&error)),
    }
}

/// The data handle of `user`; none is a fault of the binary.
pub(crate) fn data_of(state: &DavState, user: &VerifiedUser) -> Result<PackageData, DavError> {
    state.cx.as_user(user.user()).ok_or_else(|| {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        server_error()
    })
}

/// The rows of `collection` that match `filter`, in id order, at most `limit`: pages of [`PAGE_ROWS`] rows and
/// [`PAGE_BYTES`] bytes, each after the last id of the page before (P7). A longer list is cut, with a `warn` line
/// `dav_list_cut`. A row larger than a page alone is left out, with a `warn` line `dav_row_too_large`.
fn bounded(data: &PackageData, collection: &str, filter: &Expr, limit: usize) -> Result<Vec<Row>, DavError> {
    bounded_without(data, collection, filter, limit, None)
}

/// [`bounded`], with the column `dropped` taken out of each row of a page before the next page is read: a list of objects
/// keeps no texts (fix round 1, C1).
fn bounded_without(data: &PackageData, collection: &str, filter: &Expr, limit: usize, dropped: Option<&str>) -> Result<Vec<Row>, DavError> {
    let max_bytes = NonZeroU64::new(PAGE_BYTES).ok_or_else(server_error)?;
    let mut rows: Vec<Row> = Vec::new();
    // The first id of the next page: `id >= from` after a byte stop, `id > from` after a full page.
    let mut from: Option<(String, bool)> = None;
    loop {
        let mut page_filter = vec![filter.clone()];
        match &from {
            Some((id, true)) => page_filter.push(Expr::Gte(field("id"), Box::new(Expr::Value(Scalar::Text(id.clone()))))),
            Some((id, false)) => page_filter.push(after(id)),
            None => {}
        }
        let want = PAGE_ROWS.min(limit.saturating_add(1).saturating_sub(rows.len())).max(1);
        let page =
            data.find_within(collection, Some(&Expr::And(page_filter)), &by_id(), want, max_bytes).map_err(|error| read_error(&error))?;
        let count = page.rows.len();
        let last = page.rows.last().and_then(|row| text_of(row, "id")).map(str::to_string);
        rows.extend(page.rows.into_iter().map(|mut row| {
            if let Some(column) = dropped {
                row.remove(column);
            }
            row
        }));
        if rows.len() > limit {
            rows.truncate(limit);
            tracing::warn!(event = "dav_list_cut", collection, limit, "a list of calendars or objects is cut at maxTreeItems");
            return Ok(rows);
        }
        from = match (page.stop, last) {
            (Some(stop), _) if count == 0 => {
                tracing::warn!(event = "dav_row_too_large", collection, "a row is larger than a page of a list: it is left out");
                Some((String::from(stop.next), false))
            }
            (Some(stop), _) => Some((String::from(stop.next), true)),
            (None, Some(last)) if count == want => Some((last, false)),
            _ => return Ok(rows),
        };
    }
}

/// True when the calendar row `row` of `entry` is in the home of `user`: it is live, and the user owns it or a members
/// row that the user reads names the user.
fn in_home(data: &PackageData, entry: &CalendarEntryTyped, user: &str, row: &Row) -> Result<bool, DavError> {
    if !entry.parent_is_live(row) {
        return Ok(false);
    }
    if text_of(row, &entry.parent.owner) == Some(user) {
        return Ok(true);
    }
    let (Some(members), Some(id)) = (&entry.parent.members, text_of(row, "id")) else { return Ok(false) };
    let filter = Expr::And(vec![eq(&members.parent, id), eq(&members.user, user)]);
    let rows = data.find(&members.collection, Some(&filter), &by_id(), Some(1)).map_err(|error| read_error(&error))?;
    Ok(!rows.is_empty())
}

/// The probe of plan ruling 10: true when the user cannot make an object in the calendar `id`.
fn read_only(data: &PackageData, entry: &CalendarEntryTyped, id: &str) -> Result<bool, DavError> {
    Ok(!checked(data.can_create(&entry.objects.collection, &entry.probe_row(id)))?)
}

/// The calendar `id` of `entry` when it is in the home of `user`.
fn calendar_at(data: &PackageData, entry: &Arc<CalendarEntryTyped>, user: &str, id: &str) -> Result<Option<CalendarRef>, DavError> {
    let Some(row) = data.get(&entry.parent.collection, id).map_err(|error| read_error(&error))? else { return Ok(None) };
    if !in_home(data, entry, user, &row)? {
        return Ok(None);
    }
    let read_only = read_only(data, entry, id)?;
    Ok(Some(CalendarRef { entry: entry.clone(), parent_id: id.to_string(), row, read_only }))
}

/// The resource of the calendar path `<entry>/<segment>` of `user`: the calendar whose id is `segment` when it is in the
/// home, else the calendar whose private segment of the user is `segment` (dav-2 ruling 23; S7: the segments of this user
/// and this entry only), else a missing resource. An entry that the mapping does not have is missing too.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn resolve_calendar(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &str,
    segment: &str,
) -> Result<Resource, DavError> {
    let Some(entry) = mapping.calendar(entry).cloned() else { return Ok(Resource::Missing { parent: None }) };
    let data = data_of(state, user)?;
    let (db, own, segment) = (state.cx.db().clone(), user.id.as_str().to_string(), segment.to_string());
    blocking(move || {
        if let Some(found) = calendar_at(&data, &entry, &own, &segment)? {
            return Ok(Resource::Calendar(Box::new(found)));
        }
        for key in DeadProps::find_segment(&db, &own, &entry.name, &segment)? {
            let Some(id) = key.strip_prefix(&format!("{}:", entry.name)).map(str::to_string) else { continue };
            if let Some(found) = calendar_at(&data, &entry, &own, &id)? {
                return Ok(Resource::Calendar(Box::new(found)));
            }
        }
        Ok(Resource::Missing { parent: None })
    })
    .await
}

/// The resource of the object path `<entry>/<segment>/<name>` of `user`: the live object row at `name` of the calendar of
/// the path (read as the user, ruling P4), else a missing resource whose parent is the calendar, else (no calendar) a
/// missing resource with no parent.
///
/// # Errors
/// 507 `dav_row_too_large` (P7); 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn resolve_object(
    state: &DavState,
    user: &VerifiedUser,
    mapping: &Mapping,
    entry: &str,
    segment: &str,
    name: &str,
) -> Result<Resource, DavError> {
    let Resource::Calendar(calendar) = resolve_calendar(state, user, mapping, entry, segment).await? else {
        return Ok(Resource::Missing { parent: None });
    };
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let data = data_of(state, user)?;
    let (parent, name) = (calendar.parent_id.clone(), name.to_string());
    let row = blocking(move || object_named(&data, &objects, &parent, &name)).await?;
    Ok(match row {
        Some(row) => Resource::CalObject(calendar, row),
        None => Resource::Missing { parent: Some(Box::new(Resource::Calendar(calendar))) },
    })
}

/// The members of `calendar` (a Depth 1 listing, spec 14.1): each live object row that `user` reads, in id order, at most
/// `maxTreeItems`, each at its name (its `href`, or `<row id>.ics`). The rows are read in pages (P7); a row larger than a
/// page alone is left out with a `warn` line, and a longer list is cut with one.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage.
pub(crate) async fn objects_in(
    state: &DavState,
    user: &VerifiedUser,
    calendar: &CalendarRef,
) -> Result<Vec<(DavPath, Resource)>, DavError> {
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let data = data_of(state, user)?;
    let limit = state.settings.max_tree_items;
    let mut filter = vec![eq(&objects.map.parent, &calendar.parent_id)];
    filter.extend(objects.map.deleted_at.as_ref().map(|column| Expr::IsNull(field(column))));
    let (entry, filter) = (objects.clone(), Expr::And(filter));
    // The texts are taken out page by page: a property that needs a text reads its row again, alone.
    let rows = blocking(move || bounded_without(&data, &entry.map.collection, &filter, limit, Some(&entry.map.raw))).await?;
    let own = user.id.as_str();
    Ok(rows
        .into_iter()
        .map(|row| {
            let path = DavPath::CalObject {
                user: own.to_string(),
                entry: calendar.entry.name.clone(),
                parent: calendar.parent_id.clone(),
                href: objects.name_of(&row),
            };
            (path, Resource::CalObject(Box::new(calendar.clone()), row))
        })
        .collect())
}

/// The keys of `user` whose private segment of `entry` is `segment` and whose row is not a calendar of the home now
/// (gone, soft-deleted, or not readable): the keys that MKCALENDAR may leave in place (S23). `None` when one of them is a
/// calendar of the home.
pub(crate) fn stale_segment_keys(
    data: &PackageData,
    db: &ferrobase_data::package_scope::PackageDb,
    entry: &Arc<CalendarEntryTyped>,
    user: &str,
    segment: &str,
) -> Result<Option<Vec<String>>, DavError> {
    let keys = DeadProps::find_segment(db, user, &entry.name, segment)?;
    for key in &keys {
        let Some(id) = key.strip_prefix(&format!("{}:", entry.name)) else { continue };
        if calendar_at(data, entry, user, id)?.is_some() {
            return Ok(None);
        }
    }
    Ok(Some(keys))
}

/// The count of the live calendars that `user` owns in all the calendar entries `entries` (P12: the limit is per user),
/// at most `limit + 1`. Two entries on one parent collection and owner column count its rows once.
pub(crate) fn owned_count(data: &PackageData, entries: &[Arc<CalendarEntryTyped>], user: &str, limit: usize) -> Result<usize, DavError> {
    let mut seen = std::collections::BTreeSet::new();
    let mut count = 0usize;
    for entry in entries {
        if count > limit || !seen.insert((entry.parent.collection.as_str(), entry.parent.owner.as_str())) {
            continue;
        }
        let mut filter = vec![eq(&entry.parent.owner, user)];
        filter.extend(entry.parent.deleted_at.as_ref().map(|column| Expr::IsNull(field(column))));
        // The ids only matter here; `bounded` reads in pages of 50, so the count of 1000 is 21 reads.
        count += bounded(data, &entry.parent.collection, &Expr::And(filter), limit.saturating_add(1) - count)?.len();
    }
    Ok(count)
}

/// The value of the `order` column of a calendar, for the sort of the home: an integer, or a text; none sorts last.
fn order_of(entry: &CalendarEntryTyped, row: &Row) -> (u8, i64, String) {
    match entry.parent.order.as_ref().and_then(|column| row.get(column)) {
        Some(Value::Int(value)) => (0, *value, String::new()),
        Some(Value::Text(text)) => (0, 0, text.clone()),
        _ => (1, 0, String::new()),
    }
}

/// The calendars of `user` in the home, read with the entries of `mapping`: for each entry in mapping order, the live
/// calendars that the user owns (by the `order` column, then the id), then the live calendars of other users that a
/// members row names for the user (in the order of the members rows). At most `maxTreeItems` calendars: a longer list is
/// cut, with a `warn` line `dav_list_cut`.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub async fn calendars_in(state: &DavState, user: &VerifiedUser, mapping: &Mapping) -> Result<Vec<CalendarRef>, DavError> {
    if mapping.calendars.is_empty() {
        return Ok(Vec::new());
    }
    let data = data_of(state, user)?;
    let (entries, own, limit) = (mapping.calendars.clone(), user.id.as_str().to_string(), state.settings.max_tree_items);
    blocking(move || {
        let mut out: Vec<CalendarRef> = Vec::new();
        for entry in &entries {
            let left = limit.saturating_sub(out.len());
            let mut filter = vec![eq(&entry.parent.owner, &own)];
            filter.extend(entry.parent.deleted_at.as_ref().map(|column| Expr::IsNull(field(column))));
            let mut owned = bounded(&data, &entry.parent.collection, &Expr::And(filter), left)?;
            owned.sort_by(|a, b| order_of(entry, a).cmp(&order_of(entry, b)).then_with(|| text_of(a, "id").cmp(&text_of(b, "id"))));
            let mut rows = owned;
            if let Some(members) = &entry.parent.members {
                let left = left.saturating_sub(rows.len());
                for member in bounded(&data, &members.collection, &eq(&members.user, &own), left)? {
                    let Some(id) = text_of(&member, &members.parent) else { continue };
                    if rows.iter().any(|row| text_of(row, "id") == Some(id)) {
                        continue;
                    }
                    let Some(row) = data.get(&entry.parent.collection, id).map_err(|error| read_error(&error))? else { continue };
                    if entry.parent_is_live(&row) && text_of(&row, &entry.parent.owner) != Some(own.as_str()) {
                        rows.push(row);
                    }
                }
            }
            for row in rows {
                let Some(id) = text_of(&row, "id").map(str::to_string) else { continue };
                let read_only = read_only(&data, entry, &id)?;
                out.push(CalendarRef { entry: entry.clone(), parent_id: id, row, read_only });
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

/// The calendars of `user` in the home, with the mapping of the current generation. A request that holds a mapping
/// calls [`calendars_in`] with it, so that one request sees one generation.
///
/// # Errors
/// 503 for a stopped read or when no pool runs; 500 for a fault of the storage or a context with no data parts.
pub async fn calendars_of(state: &DavState, user: &VerifiedUser) -> Result<Vec<CalendarRef>, DavError> {
    let mapping = state.mapping.current(state).await?;
    calendars_in(state, user, &mapping).await
}

/// The default calendar of a home (spec 14.1): the first calendar that the user owns in an entry with
/// `schedulingDefault`, else the first calendar that the user owns.
#[must_use]
pub fn default_calendar<'a>(calendars: &'a [CalendarRef], user: &str) -> Option<&'a CalendarRef> {
    let owned = || calendars.iter().filter(|calendar| calendar.is_owned_by(user));
    owned().find(|calendar| calendar.entry.scheduling_default).or_else(|| owned().next())
}
