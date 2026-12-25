//! The newest change of a scope that a user sees (spec 17.3; plan dav-4, Task 4b): the number of the `getctag` and of
//! the `sync-token` of a folder, a calendar and an address book, computed as the user.
//!
//! A change of a scope is an event: a row of the scope (its `_seq`) or a departure (the `seq` of the row that left). A
//! user sees an event when:
//!
//! - its id has a name for the user in `_dav_sync_names`: the user got the member from a sync, so each later change of
//!   the row is a change for the user, also a change that hides the row, and so is its departure;
//! - else, it is a row of the scope that the user reads now: the read rule as the user, and for an object with no stored
//!   text its `read` hook (S33). A hook that fails does not hide the row.
//!
//! Each other event (a row that the user cannot read and never got, the departure of such a row) does not move the
//! value, so the ctag and the token tell nothing of the rows that the user cannot read.
//!
//! The events are read with full authority (ids and numbers only), from the newest down, in windows of sequence numbers
//! that grow twice at each step; the events of a window are checked as the user in groups of [`PAGE_ROWS`], newest first,
//! and the first event that the user sees ends the search. Usually that is the newest event: one window, one group. At
//! most `maxTreeItems` events are checked, and a window keeps at most that many; past the bound the value is 0, which the
//! scope row and the horizon then raise (a sync from a lower token lists more, never less).

use std::collections::{BTreeMap, VecDeque};

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::departures::MAX_SCOPE_READ;
use ferrobase_data::{Expr, Row, Scalar};
use ferrobase_packages::package_data::PackageChanges;

use crate::caldav::query::{Pages, live_in};
use crate::error::DavError;
use crate::mapping::{FileEntry, Mapping};
use crate::object::get::read_hook_hides;
use crate::object::{ObjectEntry, PAGE_ROWS};
use crate::parent::data_of;
use crate::resolve::{Reread, blocking, read_error, reread, text_of};
use crate::state::DavState;
use crate::sync::{SyncScope, changes_of, known_names};

/// The width of the first window of sequence numbers.
const FIRST_WINDOW: u64 = 64;

/// What decides if a user reads a row of a scope.
#[derive(Clone, Copy)]
pub(crate) enum ScopeKind<'a> {
    /// A folder of a file entry: a row is a member as a sync reads it again (`reread`).
    Folder(&'a FileEntry),
    /// A calendar or an address book: its object entry, and the mapping of the request (for the `read` hook).
    Objects(&'a ObjectEntry, &'a Mapping),
}

/// One event of a scope: the row id, its sequence number, and true for a row of the scope (false: a departure).
type Event = (String, u64, bool);

/// The number of the `getctag` and of the `sync-token` of `scope` for `user` (spec 17.3): the largest of the newest event
/// that the user sees, the `_seq` of the scope row (the row `scope.scope` of `parents`, which the user reads: it is the
/// collection of the request) and the horizon of the scope. Gives the database id and the number.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or of a hook call.
pub(crate) async fn user_seq(
    state: &DavState,
    user: &VerifiedUser,
    kind: ScopeKind<'_>,
    scope: &SyncScope,
    parents: &str,
) -> Result<(u64, u64), DavError> {
    let changes = changes_of(state)?;
    let (read_scope, parents) = (scope.clone(), parents.to_string());
    let (database, parent_seq, horizon, top) = blocking(move || {
        let database = changes.database_id().map_err(|error| crate::sync::query_error(&error))?;
        let parent_seq = changes.newest_in_scope(&parents, "id", &read_scope.scope).map_err(|error| read_error(&error))?;
        let horizon = changes.horizon(&read_scope.collection, &read_scope.scope_column).map_err(|error| read_error(&error))?;
        let top = changes
            .newest_in_scope(&read_scope.collection, &read_scope.scope_column, &read_scope.scope)
            .map_err(|error| read_error(&error))?;
        Ok((database, parent_seq, horizon, top))
    })
    .await?;
    let seen = newest_seen(state, user, kind, scope, top).await?;
    Ok((database, seen.max(parent_seq).max(horizon.unwrap_or(0))))
}

/// The number of the newest event of `scope` at or below `top` that `user` sees; 0 for none.
async fn newest_seen(state: &DavState, user: &VerifiedUser, kind: ScopeKind<'_>, scope: &SyncScope, top: u64) -> Result<u64, DavError> {
    let most = state.settings.max_tree_items;
    let mut high = top;
    let mut width = FIRST_WINDOW;
    let mut checked = 0usize;
    while high > 0 {
        let low = high.saturating_sub(width);
        let changes = changes_of(state)?;
        let read_scope = scope.clone();
        let (events, trimmed) = blocking(move || window(&changes, &read_scope, low, high, most)).await?;
        for group in events.chunks(PAGE_ROWS) {
            if let Some(seq) = first_seen(state, user, kind, scope, group).await? {
                return Ok(seq);
            }
            checked = checked.saturating_add(group.len());
            if checked >= most {
                return Ok(0);
            }
        }
        // The older events of a trimmed window were not read: the search ends at the bound.
        if trimmed {
            return Ok(0);
        }
        high = low;
        width = width.saturating_mul(2);
    }
    Ok(0)
}

/// The events of `scope` with a number above `low` and at or below `high`, newest first, at most `cap` of them, and true
/// when older events of the window were left out. The reads are pages of [`MAX_SCOPE_READ`] in sequence order; a page
/// never splits one commit, so the next page starts after its last number. Only the newest `cap` rows and `cap`
/// departures are kept while the pages are read, so a large window does not fill the memory.
fn window(changes: &PackageChanges, scope: &SyncScope, low: u64, high: u64, cap: usize) -> Result<(Vec<Event>, bool), DavError> {
    let (collection, column, id) = (&scope.collection, &scope.scope_column, &scope.scope);
    let mut rows: VecDeque<Event> = VecDeque::new();
    let mut trimmed = false;
    let mut keep = |list: &mut VecDeque<Event>, event: Event| {
        list.push_back(event);
        if list.len() > cap {
            list.pop_front();
            trimmed = true;
        }
    };
    let mut after = low;
    loop {
        let page = changes.changed(collection, column, id, Some(after), MAX_SCOPE_READ, None).map_err(|error| read_error(&error))?;
        let (full, last) = (page.rows.len() >= MAX_SCOPE_READ, page.rows.last().map(|(_, seq)| *seq));
        for (row, seq) in page.rows.into_iter().filter(|(_, seq)| *seq <= high) {
            keep(&mut rows, (row.as_str().to_string(), seq, true));
        }
        match last {
            Some(last) if full && last < high => after = last,
            _ => break,
        }
    }
    let mut departed: VecDeque<Event> = VecDeque::new();
    let mut after = low;
    loop {
        let page = changes.departed(collection, column, id, after, MAX_SCOPE_READ).map_err(|error| read_error(&error))?;
        let (full, last) = (page.len() >= MAX_SCOPE_READ, page.last().map(|(_, seq)| *seq));
        for (row, seq) in page.into_iter().filter(|(_, seq)| *seq <= high) {
            keep(&mut departed, (row.as_str().to_string(), seq, false));
        }
        match last {
            Some(last) if full && last < high => after = last,
            _ => break,
        }
    }
    let mut events: Vec<Event> = rows.into_iter().chain(departed).collect();
    events.sort_by(|a, b| (b.1, &b.0, b.2).cmp(&(a.1, &a.0, a.2)));
    if events.len() > cap {
        events.truncate(cap);
        trimmed = true;
    }
    Ok((events, trimmed))
}

/// The number of the first event of `group` (newest first) that `user` sees, if any.
async fn first_seen(
    state: &DavState,
    user: &VerifiedUser,
    kind: ScopeKind<'_>,
    scope: &SyncScope,
    group: &[Event],
) -> Result<Option<u64>, DavError> {
    let mut ids: Vec<String> = group.iter().map(|(id, _, _)| id.clone()).collect();
    ids.sort();
    ids.dedup();
    let db = state.cx.db().clone();
    let (user_id, names_scope) = (user.id.as_str().to_string(), scope.clone());
    let known = blocking(move || known_names(&db, &user_id, &names_scope, ids)).await?;
    let mut rows: Vec<String> = group.iter().filter(|(id, _, row)| *row && !known.contains_key(id)).map(|(id, _, _)| id.clone()).collect();
    rows.sort();
    rows.dedup();
    let mut readable = readable_rows(state, user, kind, scope, rows).await?;
    for (id, seq, row) in group {
        if known.contains_key(id) {
            return Ok(Some(*seq));
        }
        if !*row {
            continue;
        }
        let Some(read) = readable.remove(id) else { continue };
        let hidden = match (kind, read) {
            (ScopeKind::Objects(entry, mapping), Some(read)) => read_hook_hides(state, user, mapping, entry, &read).await?,
            _ => false,
        };
        if !hidden {
            return Ok(Some(*seq));
        }
    }
    Ok(None)
}

/// The rows `ids` of `scope` that the read rule lets `user` read as members, by id: for an object entry with the row as
/// the user reads it (its `read` hook runs later, only when it is needed), for a folder with no row.
async fn readable_rows(
    state: &DavState,
    user: &VerifiedUser,
    kind: ScopeKind<'_>,
    scope: &SyncScope,
    ids: Vec<String>,
) -> Result<BTreeMap<String, Option<Row>>, DavError> {
    let mut readable = BTreeMap::new();
    if ids.is_empty() {
        return Ok(readable);
    }
    match kind {
        ScopeKind::Folder(entry) => {
            for row in reread(state, user, entry, &scope.scope, ids).await? {
                if let Reread::Member { id, .. } = row {
                    readable.insert(id, None);
                }
            }
        }
        ScopeKind::Objects(entry, _) => {
            let handle = data_of(state, user)?;
            let mut terms = live_in(entry, &scope.scope);
            terms.push(Expr::In(Box::new(Expr::Field("id".to_string())), ids.into_iter().map(Scalar::Text).collect()));
            let mut pages = Pages::new(Expr::And(terms));
            while let Some(page) = pages.next(&handle, entry).await? {
                for row in page {
                    if let Some(id) = text_of(&row, "id").map(str::to_string) {
                        readable.insert(id, Some(row));
                    }
                }
            }
        }
    }
    Ok(readable)
}
