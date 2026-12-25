//! The reads of the parent rows of the object entries (calendars and address books) and of their objects, which the
//! calendar home and the address-book home share (spec 10.1, 12; plan ruling P7). Each read is a call of the
//! act-as-user handle, and the caller runs it in `resolve::blocking`.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm, Row, Scalar};
use ferrobase_packages::package_data::PackageData;

use crate::auth::server_error;
use crate::caldav::entry::ParentMap;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::resolve::{read_error, text_of};
use crate::state::DavState;

/// The most rows of one page of a read of a home (plan ruling P7).
const PAGE_ROWS: usize = 50;

/// The most stored bytes of one page of a read of a home (plan ruling P7): 64 MiB.
const PAGE_BYTES: u64 = 64 * 1024 * 1024;

/// The expression of the column `name`.
pub(crate) fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

/// `name = text`.
pub(crate) fn eq(name: &str, text: &str) -> Expr {
    Expr::Eq(field(name), Box::new(Expr::Value(Scalar::Text(text.to_string()))))
}

/// `id > id`.
fn after(id: &str) -> Expr {
    Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(id.to_string()))))
}

/// The order by id.
pub(crate) fn by_id() -> [OrderTerm; 1] {
    [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }]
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
pub(crate) fn bounded(data: &PackageData, collection: &str, filter: &Expr, limit: usize) -> Result<Vec<Row>, DavError> {
    bounded_without(data, collection, filter, limit, None)
}

/// [`bounded`], with the column `dropped` taken out of each row of a page before the next page is read: a list of objects
/// keeps no texts (fix round 1, C1).
pub(crate) fn bounded_without(
    data: &PackageData,
    collection: &str,
    filter: &Expr,
    limit: usize,
    dropped: Option<&str>,
) -> Result<Vec<Row>, DavError> {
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
            tracing::warn!(event = "dav_list_cut", collection, limit, "a list of rows is cut at maxTreeItems");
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

/// True when the parent row `row` of `parent` is in the home of `user`: it is live, and the user owns it or a members
/// row that the user reads names the user.
pub(crate) fn in_home(data: &PackageData, parent: &ParentMap, user: &str, row: &Row) -> Result<bool, DavError> {
    if !parent.is_live(row) {
        return Ok(false);
    }
    if text_of(row, &parent.owner) == Some(user) {
        return Ok(true);
    }
    let (Some(members), Some(id)) = (&parent.members, text_of(row, "id")) else { return Ok(false) };
    let filter = Expr::And(vec![eq(&members.parent, id), eq(&members.user, user)]);
    let rows = data.find(&members.collection, Some(&filter), &by_id(), Some(1)).map_err(|error| read_error(&error))?;
    Ok(!rows.is_empty())
}

/// The parent row `id` of `parent` when it is in the home of `user` ([`in_home`]).
pub(crate) fn home_row(data: &PackageData, parent: &ParentMap, user: &str, id: &str) -> Result<Option<Row>, DavError> {
    let Some(row) = data.get(&parent.collection, id).map_err(|error| read_error(&error))? else { return Ok(None) };
    Ok(in_home(data, parent, user, &row)?.then_some(row))
}

/// The probe of plan ruling 10: true when the user cannot make the object `probe` in `collection`.
pub(crate) fn read_only(data: &PackageData, collection: &str, probe: &Row) -> Result<bool, DavError> {
    Ok(!crate::files::allowed(data.can_create(collection, probe))?)
}

/// The keys of `user` whose private segment of the entry `entry` is `segment` and whose row is not in the home now (gone,
/// soft-deleted, or not readable): the keys that MKCALENDAR and MKCOL may leave in place (S23). `None` when one of them
/// is a parent row of `parent` in the home.
pub(crate) fn stale_segment_keys(
    data: &PackageData,
    db: &PackageDb,
    parent: &ParentMap,
    entry: &str,
    user: &str,
    segment: &str,
) -> Result<Option<Vec<String>>, DavError> {
    let keys = DeadProps::find_segment(db, user, entry, segment)?;
    for key in &keys {
        let Some(id) = key.strip_prefix(&format!("{entry}:")) else { continue };
        if home_row(data, parent, user, id)?.is_some() {
            return Ok(None);
        }
    }
    Ok(Some(keys))
}

/// Adds to `rows` the live parent rows of other users that a members row of `parent` names for `user`, in the order of
/// the members rows, at most `left` members rows read. A row that `rows` has is not added again.
pub(crate) fn add_shared(data: &PackageData, parent: &ParentMap, user: &str, left: usize, rows: &mut Vec<Row>) -> Result<(), DavError> {
    let Some(members) = &parent.members else { return Ok(()) };
    for member in bounded(data, &members.collection, &eq(&members.user, user), left)? {
        let Some(id) = text_of(&member, &members.parent) else { continue };
        if rows.iter().any(|row| text_of(row, "id") == Some(id)) {
            continue;
        }
        let Some(row) = data.get(&parent.collection, id).map_err(|error| read_error(&error))? else { continue };
        if parent.is_live(&row) && text_of(&row, &parent.owner) != Some(user) {
            rows.push(row);
        }
    }
    Ok(())
}

/// The filter of the live parent rows that `user` owns.
pub(crate) fn owned_filter(parent: &ParentMap, user: &str) -> Expr {
    let mut filter = vec![eq(&parent.owner, user)];
    filter.extend(parent.deleted_at.as_ref().map(|column| Expr::IsNull(field(column))));
    Expr::And(filter)
}

/// The count of the live parent rows that `user` owns in all the parents `parents` (the limit is per user: P12, R-C4),
/// at most `limit + 1`. Two entries on one parent collection and owner column count its rows once.
pub(crate) fn owned_count(data: &PackageData, parents: &[ParentMap], user: &str, limit: usize) -> Result<usize, DavError> {
    let mut seen = BTreeSet::new();
    let mut count = 0usize;
    for parent in parents {
        if count > limit || !seen.insert((parent.collection.as_str(), parent.owner.as_str())) {
            continue;
        }
        // The ids only matter here; `bounded` reads in pages of 50, so the count of 1000 is 21 reads.
        count += bounded(data, &parent.collection, &owned_filter(parent, user), limit.saturating_add(1) - count)?.len();
    }
    Ok(count)
}
