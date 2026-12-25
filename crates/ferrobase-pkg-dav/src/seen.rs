//! The changes of a scope that a user sees (spec 17.3; plan dav-4, Task 4b): the number of the `getctag` and of the
//! `sync-token` of a folder, a calendar and an address book, computed as the user, and the check that a sync page counts
//! only the changes that the user sees.
//!
//! A change of a scope is an event: a row of the scope (its `_seq`) or a departure (the `seq` of the row that left). A
//! user sees an event when:
//!
//! - its id has a name for the user in `_dav_sync_names`: the user got the member from a sync or a listing, so each later
//!   change of the row is a change for the user, also a change that hides the row, and so is its departure;
//! - else, it is a row of the scope that the user reads now: the read rule as the user, and for an object with no stored
//!   text its `read` hook (S33). A hook that fails does not hide the row.
//!
//! Each other event (a row that the user cannot read and never got, the departure of such a row) does not move the
//! value, so the ctag and the token tell nothing of the rows that the user cannot read.
//!
//! The events are read with full authority (ids and numbers only), from the newest down, in windows of sequence numbers
//! that grow twice at each step; the events of a window are checked as the user in groups of [`PAGE_ROWS`], newest first,
//! and the first event that the user sees ends the search. Usually that is the newest event: one window, one group. Three
//! bounds hold (review I2, M2):
//!
//! - at most `maxTreeItems` events are checked, and a window read stops after the events that are left to check;
//! - a window that holds more events than are left starts again at one commit, and at most four times `maxTreeItems`
//!   events are read in all;
//! - at most [`HOOK_REFUSALS`] rows are refused by a `read` hook.
//!
//! Past a bound the value is 0, which the scope row and the horizon then raise (a sync from a lower token lists more,
//! never less). A row past the bound of the hook refusals is [`Flag::Unchecked`]: it is never counted as seen or as
//! hidden. The bound is a work bound of one request: the ctag search then ends with the value 0 (from the checked rows,
//! which are all hidden), and a sync page ends at the last commit that was checked whole (`crate::sync`; Task 4b fix
//! round 3).

use std::collections::BTreeMap;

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
use crate::sync::{Event, SyncScope, changes_of, known_names};

/// The width of the first window of sequence numbers.
const FIRST_WINDOW: u64 = 64;

/// The most rows that a `read` hook refuses in one computation (review M2). Another user who writes rows that the hook
/// refuses to a user cannot make one ctag call the hook more often.
pub(crate) const HOOK_REFUSALS: usize = PAGE_ROWS;

/// What decides if a user reads a row of a scope.
#[derive(Clone, Copy)]
pub(crate) enum ScopeKind<'a> {
    /// A folder of a file entry: a row is a member as a sync reads it again (`reread`).
    Folder(&'a FileEntry),
    /// A calendar or an address book: its object entry, and the mapping of the request (for the `read` hook).
    Objects(&'a ObjectEntry, &'a Mapping),
}

/// What the check of one event found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flag {
    /// The user sees the event.
    Seen,
    /// The user does not see the event.
    Hidden,
    /// The row needs a `read` hook call, and [`HOOK_REFUSALS`] rows were refused before: it was not checked.
    Unchecked,
}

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

/// The number of the newest event of `scope` at or below `top` that `user` sees; 0 for none and past a bound.
async fn newest_seen(state: &DavState, user: &VerifiedUser, kind: ScopeKind<'_>, scope: &SyncScope, top: u64) -> Result<u64, DavError> {
    let mut checker = Checker::new(state, user, kind, scope);
    let mut search = Search::new(top, state.settings.max_tree_items);
    while let Some((low, high, limit)) = search.next_window() {
        let changes = changes_of(state)?;
        let read_scope = scope.clone();
        let read =
            blocking(move || window(&ScopeEvents { changes: &changes, scope: &read_scope }, low, high, limit, MAX_SCOPE_READ)).await?;
        let events = match read {
            Window::Events { events, read } => {
                search.read(read);
                events
            }
            Window::Over { read } => {
                if !search.over(read) {
                    return Ok(0);
                }
                continue;
            }
        };
        for group in events.chunks(PAGE_ROWS) {
            let flags = checker.flags(group, true).await?;
            for ((_, seq, _), flag) in group.iter().zip(flags) {
                match flag {
                    Flag::Seen => return Ok(*seq),
                    // Only checked rows count (Task 4b fix round 3). Each row above this one was checked and is hidden,
                    // so their commits do not count either: a hidden add must not move the ctag.
                    Flag::Unchecked => return Ok(0),
                    Flag::Hidden => {}
                }
            }
        }
        search.checked(low, events.len());
    }
    Ok(0)
}

/// The steps of the search of [`newest_seen`], with no reads: the windows from `top` down and the bounds (review I2).
#[derive(Debug)]
struct Search {
    high: u64,
    width: u64,
    checked: usize,
    reads: usize,
    most: usize,
}

impl Search {
    fn new(top: u64, most: usize) -> Search {
        Search { high: top, width: FIRST_WINDOW, checked: 0, reads: 0, most }
    }

    /// The next window: its low number (not in it), its high number, and the most events to read in it. `None` when the
    /// search ends: at the number 0, or at a bound.
    fn next_window(&self) -> Option<(u64, u64, usize)> {
        if self.high == 0 || self.checked >= self.most || self.reads >= self.most.saturating_mul(4) {
            return None;
        }
        let width = self.width.min(u64::try_from(self.most).unwrap_or(u64::MAX)).max(1);
        Some((self.high.saturating_sub(width), self.high, self.most - self.checked))
    }

    /// `read` events were read.
    fn read(&mut self, read: usize) {
        self.reads = self.reads.saturating_add(read);
    }

    /// The window held more events than are left to check, after `read` events: it starts again at one commit. False when
    /// it was one commit: the search ends.
    fn over(&mut self, read: usize) -> bool {
        self.read(read);
        if self.width <= 1 {
            return false;
        }
        self.width = 1;
        true
    }

    /// The `events` of the window above `low` were checked, and the user sees none: the next window is below it, two
    /// times as wide.
    fn checked(&mut self, low: u64, events: usize) {
        self.checked = self.checked.saturating_add(events);
        self.high = low;
        self.width = self.width.saturating_mul(2);
    }
}

/// The pages of the events of one scope, in sequence order, after a number.
trait EventPages {
    /// At most about `limit` rows after `after` (a page never splits one commit), at most `most` + 1 in all.
    fn rows(&self, after: u64, limit: usize, most: usize) -> Result<Vec<(String, u64)>, DavError>;
    /// At most about `limit` departures after `after` (a page never splits one commit).
    fn departures(&self, after: u64, limit: usize) -> Result<Vec<(String, u64)>, DavError>;
}

/// The events of `scope` in `changes`.
struct ScopeEvents<'a> {
    changes: &'a PackageChanges,
    scope: &'a SyncScope,
}

impl EventPages for ScopeEvents<'_> {
    fn rows(&self, after: u64, limit: usize, most: usize) -> Result<Vec<(String, u64)>, DavError> {
        let (collection, column, id) = (&self.scope.collection, &self.scope.scope_column, &self.scope.scope);
        let page = self.changes.changed(collection, column, id, Some(after), limit, Some(most)).map_err(|error| read_error(&error))?;
        Ok(page.rows.into_iter().map(|(row, seq)| (row.as_str().to_string(), seq)).collect())
    }

    fn departures(&self, after: u64, limit: usize) -> Result<Vec<(String, u64)>, DavError> {
        let (collection, column, id) = (&self.scope.collection, &self.scope.scope_column, &self.scope.scope);
        let page = self.changes.departed(collection, column, id, after, limit).map_err(|error| read_error(&error))?;
        Ok(page.into_iter().map(|(row, seq)| (row.as_str().to_string(), seq)).collect())
    }
}

/// What one window read gave.
#[derive(Debug, PartialEq, Eq)]
enum Window {
    /// Each event of the window, newest first, and the number of events read.
    Events { events: Vec<Event>, read: usize },
    /// The window holds more than the limit of events; `read` events were read before the read stopped.
    Over { read: usize },
}

/// The events of a window: the numbers above `low` and at or below `high`, newest first. The reads are pages of `page`
/// events in sequence order; the read stops when the window holds more than `limit` events (review I2), so one window
/// reads at most `limit` events and one page more.
fn window(source: &impl EventPages, low: u64, high: u64, limit: usize, page: usize) -> Result<Window, DavError> {
    let mut events: Vec<Event> = Vec::new();
    let mut read = 0usize;
    for is_row in [true, false] {
        let mut after = low;
        loop {
            let left = limit.saturating_sub(events.len());
            let list = if is_row { source.rows(after, page, left)? } else { source.departures(after, page)? };
            read = read.saturating_add(list.len());
            let (full, last) = (list.len() >= page, list.last().map(|(_, seq)| *seq));
            events.extend(list.into_iter().filter(|(_, seq)| *seq <= high).map(|(id, seq)| (id, seq, is_row)));
            if events.len() > limit {
                return Ok(Window::Over { read });
            }
            match last {
                Some(last) if full && last < high => after = last,
                _ => break,
            }
        }
    }
    events.sort_by(|a, b| (b.1, &b.0, b.2).cmp(&(a.1, &a.0, a.2)));
    Ok(Window::Events { events, read })
}

/// The checks of one computation as one user: the scope, and the hook refusals that are left ([`HOOK_REFUSALS`]).
pub(crate) struct Checker<'a> {
    state: &'a DavState,
    user: &'a VerifiedUser,
    kind: ScopeKind<'a>,
    scope: &'a SyncScope,
    refusals: usize,
}

impl<'a> Checker<'a> {
    /// The checks of `scope` as `user`.
    pub(crate) fn new(state: &'a DavState, user: &'a VerifiedUser, kind: ScopeKind<'a>, scope: &'a SyncScope) -> Checker<'a> {
        Checker { state, user, kind, scope, refusals: HOOK_REFUSALS }
    }

    /// The flag of each event of `group`, in its order. With `first`, the checks stop at the first event that is not
    /// [`Flag::Hidden`]: each later event is `Hidden`, and runs no hook.
    ///
    /// # Errors
    /// 503 for a stopped read; 500 for a fault of the storage or of a hook call.
    pub(crate) async fn flags(&mut self, group: &[Event], first: bool) -> Result<Vec<Flag>, DavError> {
        let mut ids: Vec<String> = group.iter().map(|(id, _, _)| id.clone()).collect();
        ids.sort();
        ids.dedup();
        let db = self.state.cx.db().clone();
        let (user_id, names_scope) = (self.user.id.as_str().to_string(), self.scope.clone());
        let known = blocking(move || known_names(&db, &user_id, &names_scope, ids)).await?;
        let mut rows: Vec<String> =
            group.iter().filter(|(id, _, row)| *row && !known.contains_key(id)).map(|(id, _, _)| id.clone()).collect();
        rows.sort();
        rows.dedup();
        let readable = readable_rows(self.state, self.user, self.kind, self.scope, rows).await?;
        let mut flags = Vec::with_capacity(group.len());
        let mut done = false;
        for (id, _, row) in group {
            let flag = match (done, known.contains_key(id), *row, readable.get(id)) {
                (true, ..) | (false, false, false, _) | (false, false, true, None) => Flag::Hidden,
                (false, true, ..) | (false, false, true, Some(None)) => Flag::Seen,
                (false, false, true, Some(Some(read))) => self.hook_flag(read).await?,
            };
            done = first && flag != Flag::Hidden;
            flags.push(flag);
        }
        Ok(flags)
    }

    /// As [`Checker::flags`] with no bound of the hook refusals: each event of `group` is checked (Task 4b fix round 4,
    /// for the first commit of a sync page, at most `maxTreeItems` events). Its refusals are taken from those left.
    ///
    /// # Errors
    /// As [`Checker::flags`].
    pub(crate) async fn whole_flags(&mut self, group: &[Event]) -> Result<Vec<Flag>, DavError> {
        let left = self.refusals;
        self.refusals = usize::MAX;
        let flags = self.flags(group, false).await;
        let used = usize::MAX - self.refusals;
        self.refusals = left.saturating_sub(used);
        flags
    }

    /// The flag of the readable object row `row`: the `read` hook decides (S33), while refusals are left.
    async fn hook_flag(&mut self, row: &Row) -> Result<Flag, DavError> {
        let ScopeKind::Objects(entry, mapping) = self.kind else { return Ok(Flag::Seen) };
        if self.refusals == 0 && entry.raw_of(row).is_empty() {
            return Ok(Flag::Unchecked);
        }
        if read_hook_hides(self.state, self.user, mapping, entry, row).await? {
            self.refusals = self.refusals.saturating_sub(1);
            return Ok(Flag::Hidden);
        }
        Ok(Flag::Seen)
    }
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// A page source on fixed lists, which counts its page reads.
    struct Fake {
        rows: Vec<(String, u64)>,
        departures: Vec<(String, u64)>,
        pages: Cell<usize>,
    }

    impl Fake {
        fn new(rows: &[u64], departures: &[u64]) -> Fake {
            let list = |seqs: &[u64], tag: &str| seqs.iter().enumerate().map(|(n, seq)| (format!("{tag}{n}"), *seq)).collect();
            Fake { rows: list(rows, "r"), departures: list(departures, "d"), pages: Cell::new(0) }
        }

        fn page_of(&self, list: &[(String, u64)], after: u64, limit: usize) -> Vec<(String, u64)> {
            self.pages.set(self.pages.get() + 1);
            let mut page: Vec<(String, u64)> = list.iter().filter(|(_, seq)| *seq > after).take(limit).cloned().collect();
            // A page never splits one commit.
            let last = page.last().map(|(_, seq)| *seq);
            let rest: Vec<(String, u64)> = list.iter().filter(|item| Some(item.1) == last && !page.contains(item)).cloned().collect();
            page.extend(rest);
            page
        }
    }

    impl EventPages for Fake {
        fn rows(&self, after: u64, limit: usize, most: usize) -> Result<Vec<(String, u64)>, DavError> {
            let mut page = self.page_of(&self.rows, after, limit);
            page.truncate(most.saturating_add(1));
            Ok(page)
        }

        fn departures(&self, after: u64, limit: usize) -> Result<Vec<(String, u64)>, DavError> {
            Ok(self.page_of(&self.departures, after, limit))
        }
    }

    #[test]
    fn a_window_gives_its_events_newest_first() {
        let fake = Fake::new(&[2, 5, 9], &[4, 12]);
        let Ok(Window::Events { events, read }) = window(&fake, 3, 10, 10, 2) else { panic!("no events") };
        let seqs: Vec<(u64, bool)> = events.iter().map(|(_, seq, row)| (*seq, *row)).collect();
        assert_eq!(seqs, vec![(9, true), (5, true), (4, false)]);
        assert_eq!(read, 4);
    }

    #[test]
    fn a_window_read_stops_past_its_limit() {
        // 10,000 rows of one window: the read stops one row past the limit, not at the end of the window.
        let rows: Vec<u64> = (1..=10_000).collect();
        let fake = Fake::new(&rows, &[]);
        let answer = window(&fake, 0, 10_000, 25, 10);
        assert_eq!(answer.ok(), Some(Window::Over { read: 26 }));
        assert_eq!(fake.pages.get(), 3);
    }

    #[test]
    fn a_search_starts_again_at_one_commit_and_ends_at_its_bounds() {
        let mut search = Search::new(1000, 100);
        assert_eq!(search.next_window(), Some((936, 1000, 100)));
        assert!(search.over(150));
        assert_eq!(search.next_window(), Some((999, 1000, 100)));
        // One commit over the limit ends the search.
        assert!(!search.over(150));
        let mut search = Search::new(1000, 100);
        search.checked(936, 60);
        assert_eq!(search.next_window(), Some((836, 936, 40)));
        search.checked(836, 40);
        assert_eq!(search.next_window(), None);
        // The width is at most `maxTreeItems`, and the reads in all at most four times it.
        let mut search = Search::new(1_000_000, 100);
        search.width = 1 << 20;
        assert_eq!(search.next_window(), Some((999_900, 1_000_000, 100)));
        search.read(400);
        assert_eq!(search.next_window(), None);
    }
}
