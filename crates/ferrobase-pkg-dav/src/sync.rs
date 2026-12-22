//! The sync token (spec 17.1), `sync-collection` (spec 17.2; plan ruling 12) and the ctag (spec 17.3) of a file folder.
//!
//! A scope is one folder: the rows of `items` whose `parent` is the folder id. The core gives the ids of the rows of the
//! scope that changed after a sequence number (`changed`) and of the rows that left it (`departed`), with full authority
//! (spec 8.4). `dav` reads each changed row again as the user: a row that the rules hide, a soft-deleted row (the staging
//! mark of a COPY included) and a row that is no longer in the folder is gone (404), never a member.
//!
//! A gone member is a `response` with the href that the client knows. A departure has only the id of the row, and the row
//! can be gone, renamed or hidden from the user, so `dav` keeps the name that it gave each user for each member of a
//! scope in the private table `_dav_sync_names` (Task 11): the href of a gone member is that name, and a member whose
//! name changed also gets a 404 for its old name. A gone row with no stored name for the user is left out: the user
//! never got it from a sync, and a name read now could be the name of a row that the user cannot read, or of another
//! member.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::departures::MAX_SCOPE_READ;
use ferrobase_data::{QueryError, WriteError};
use ferrobase_packages::package_data::PackageChanges;
use rusqlite::OptionalExtension as _;

use crate::auth::server_error;
use crate::error::{DavError, Precondition};
use crate::mapping::FileEntry;
use crate::resolve::{Reread, Resource, blocking, read_error, reread};
use crate::state::DavState;

/// The text before the parts of a token.
const PREFIX: &str = "urn:ferrobase:dav:sync:";

/// `urn:ferrobase:dav:sync:<database id>:<entry>:<scope id>:<seq>` **[hard]**
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncToken {
    /// The id of the database.
    pub database: u64,
    /// The name of the entry.
    pub entry: String,
    /// The id of the scope: the folder id.
    pub scope: String,
    /// A commit number of `_meta.seq`.
    pub seq: u64,
}

impl SyncToken {
    /// The token of `text`; `None` for another form. The entry name can hold `:`: the database id is the first part, the
    /// scope id and the number are the last two.
    #[must_use]
    pub fn parse(text: &str) -> Option<SyncToken> {
        let rest = text.strip_prefix(PREFIX)?;
        let (database, rest) = rest.split_once(':')?;
        let (rest, seq) = rest.rsplit_once(':')?;
        let (entry, scope) = rest.rsplit_once(':')?;
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        if !digits(database) || !digits(seq) || entry.is_empty() || scope.is_empty() {
            return None;
        }
        Some(SyncToken { database: database.parse().ok()?, entry: entry.to_string(), scope: scope.to_string(), seq: seq.parse().ok()? })
    }

    /// The text of the token.
    #[must_use]
    pub fn to_uri(&self) -> String {
        format!("{PREFIX}{}:{}:{}:{}", self.database, self.entry, self.scope, self.seq)
    }

    /// The check of spec 17.2: the same database, entry and scope, and `seq` at or above `horizon` (Task 11 fix round 1,
    /// I1). The horizon is the highest number whose history can be missing: each departure above it is kept, so a token
    /// at the horizon misses nothing, and a token below it is refused. With no horizon there is no live watch of the scope
    /// column, which writes no departure: no token is valid.
    #[must_use]
    pub fn valid_for(&self, database: u64, entry: &str, scope: &str, horizon: Option<u64>) -> bool {
        self.database == database && self.entry == entry && self.scope == scope && horizon.is_some_and(|horizon| self.seq >= horizon)
    }
}

/// One scope of a collection: the object collection, its scope column and the scope id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncScope {
    /// The name of the entry.
    pub entry: String,
    /// The address of the object collection.
    pub collection: String,
    /// The scope column.
    pub scope_column: String,
    /// The scope id.
    pub scope: String,
}

impl SyncScope {
    /// The scope of the folder `folder` of `entry`: (items, parent, folder id) (plan ruling 12).
    #[must_use]
    pub fn of_folder(entry: &FileEntry, folder: &str) -> SyncScope {
        SyncScope {
            entry: entry.name.clone(),
            collection: entry.items.clone(),
            scope_column: entry.parent.clone(),
            scope: folder.to_string(),
        }
    }
}

/// A member of a sync answer.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncMember {
    /// A new or changed member that the user reads: its id, the name that the user sees and its resource.
    Changed {
        /// The row id.
        id: String,
        /// The name of the member in the folder (plan ruling 15).
        name: String,
        /// The resource of the row, read as the user (boxed: it is the largest part of a member).
        resource: Box<Resource>,
    },
    /// A member that left the folder, or that the user no longer reads: the name that the user knew.
    Gone {
        /// The row id.
        id: String,
        /// The name that `dav` gave the user for the member.
        name: String,
        /// True for a folder (its href ends with `/`).
        folder: bool,
    },
}

/// The refusal of a token (spec 17.2): 403 `valid-sync-token`.
fn invalid_token() -> DavError {
    DavError::Status { status: 403, precondition: Some(Precondition::dav("valid-sync-token")), code: "valid_sync_token" }
}

/// The refusal of a failed read of the change handle: 503 for a stopped read, else 500.
fn query_error(error: &QueryError) -> DavError {
    if matches!(error, QueryError::Stopped) {
        return DavError::Busy { retry_after: 1 };
    }
    tracing::error!(event = "dav_sync_read_failed", error = %error, "a read of the sequence numbers failed");
    server_error()
}

fn changes_of(state: &DavState) -> Result<PackageChanges, DavError> {
    state.cx.changes().ok_or_else(|| {
        tracing::error!(event = "dav_no_data", "the binary gave the package no change handle");
        server_error()
    })
}

/// One change of a scope: the row id, its sequence number, and true for a row of the scope (false: a departure).
type Event = (String, u64, bool);

/// The events of one page (spec 17.2): the rows and the departures in sequence order, cut at `cap` events on the end of
/// a commit. A page never splits one commit, so it holds the first commit at or above `floor` whole. Each event below
/// `floor` (the horizon) is in the page and does not count: a cut page ends at or above the horizon, so its token is
/// valid.
/// `full` names each list whose read hit its limit: the events of that list after its last one were not read, so the
/// page ends at the smallest last number of such a list. Gives the events of the page and true when events are left for
/// a later page.
fn page(changed: &[(String, u64)], departed: &[(String, u64)], full: (bool, bool), cap: usize, floor: Option<u64>) -> (Vec<Event>, bool) {
    let mut events: Vec<Event> = changed.iter().map(|(id, seq)| (id.clone(), *seq, true)).collect();
    events.extend(departed.iter().map(|(id, seq)| (id.clone(), *seq, false)));
    events.sort_by(|a, b| (a.1, &a.0, a.2).cmp(&(b.1, &b.0, b.2)));
    let last_of = |list: &[(String, u64)]| list.last().map(|(_, seq)| *seq);
    let bound = [(full.0, last_of(changed)), (full.1, last_of(departed))]
        .into_iter()
        .filter_map(|(full, last)| if full { last } else { None })
        .min();
    let mut taken: Vec<Event> = Vec::new();
    let mut counted = 0;
    let mut left = false;
    let mut index = 0;
    while index < events.len() {
        let seq = events[index].1;
        let end = events[index..].iter().position(|event| event.1 != seq).map_or(events.len(), |offset| index + offset);
        let old = floor.is_some_and(|floor| seq < floor);
        let fits = old || counted == 0 || counted + (end - index) <= cap;
        if !fits || bound.is_some_and(|bound| seq > bound) {
            left = true;
            break;
        }
        if !old {
            counted += end - index;
        }
        taken.extend_from_slice(&events[index..end]);
        index = end;
    }
    let more = left || bound.is_some_and(|bound| taken.last().is_some_and(|event| event.1 == bound));
    (taken, more)
}

/// The name of a member as `_dav_sync_names` keeps it: its name and true for a folder.
type Known = (String, bool);

/// The names that `dav` gave `user` for the rows `ids` of `scope`.
fn known_names(
    db: &ferrobase_data::package_scope::PackageDb,
    user: &str,
    scope: &SyncScope,
    ids: Vec<String>,
) -> Result<BTreeMap<String, Known>, DavError> {
    let (user, entry, folder) = (user.to_string(), scope.entry.clone(), scope.scope.clone());
    db.read(move |conn| {
        let mut statement =
            conn.prepare("SELECT name, folder FROM _dav_sync_names WHERE user = ?1 AND entry = ?2 AND scope = ?3 AND id = ?4")?;
        let mut names = BTreeMap::new();
        for id in ids {
            let known = statement
                .query_row(rusqlite::params![user, entry, folder, id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)))
                .optional()?;
            if let Some(known) = known {
                names.insert(id, known);
            }
        }
        Ok(names)
    })
    .map_err(|error| query_error(&error))
}

/// Keeps the name that `dav` gives `user` for each changed member of `members` (an upsert for each).
fn keep_names(
    db: &ferrobase_data::package_scope::PackageDb,
    user: &str,
    scope: &SyncScope,
    members: Vec<(String, Known)>,
    now: i64,
) -> Result<(), DavError> {
    if members.is_empty() {
        return Ok(());
    }
    let (user, entry, folder) = (user.to_string(), scope.entry.clone(), scope.scope.clone());
    db.write(move |tx| {
        for (id, (name, is_folder)) in members {
            tx.execute(
                "INSERT INTO _dav_sync_names (user, entry, scope, id, name, folder, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT (user, entry, scope, id) DO UPDATE SET name = excluded.name, folder = excluded.folder, at = excluded.at",
                rusqlite::params![user, entry, folder, id, name, i64::from(is_folder), now],
            )
            .map_err(|error| WriteError::Storage(error.to_string()))?;
        }
        Ok(())
    })
    .map_err(|error| {
        if matches!(error, WriteError::Busy) {
            return DavError::Busy { retry_after: 1 };
        }
        tracing::error!(event = "dav_sync_names_failed", code = error.code(), "the names of a sync answer cannot be kept");
        server_error()
    })
}

/// What one sync reads in `spawn_blocking`: the database id, the newest number, and the rows and departures of a page.
struct Read {
    database: u64,
    newest: u64,
    events: Vec<Event>,
    more: bool,
}

/// The refusal of a first sync of a folder with more than `maxTreeItems` rows (Task 11 fix round 1, I2): 507 with
/// `number-of-matches-within-limits` and no token. The answer never claims a full list that it is not; the client can
/// list the folder by PROPFIND (RFC 6578 section 3.8).
fn too_many_rows() -> DavError {
    DavError::Status { status: 507, precondition: Some(Precondition::dav("number-of-matches-within-limits")), code: "dav_sync_too_large" }
}

/// Each row of a first sync of `scope`, in sequence order: the page needs each row below the horizon, so that a cut page
/// ends at or above the horizon and its token is valid. The ids are read in pages of `MAX_SCOPE_READ`.
///
/// # Errors
/// 507 [`too_many_rows`] past `most` rows (`maxTreeItems`); the refusals of the read.
fn first_rows(changes: &PackageChanges, scope: &SyncScope, most: usize) -> Result<Vec<(String, u64)>, DavError> {
    let mut rows: Vec<(String, u64)> = Vec::new();
    loop {
        // The first page reads from the start (`None`), so that a row with `_seq` 0 (raw SQL wrote it) is a member too.
        let after = rows.last().map(|(_, seq)| *seq);
        // The rows with `_seq` 0 are all of one number, so a page can hold the whole scope: the bound stops it one row past
        // `most`, which is enough for the 507.
        let left = Some(most.saturating_sub(rows.len()));
        let page = changes
            .changed(&scope.collection, &scope.scope_column, &scope.scope, after, MAX_SCOPE_READ, left)
            .map_err(|error| read_error(&error))?;
        let ended = page.rows.len() < MAX_SCOPE_READ;
        rows.extend(page.rows.into_iter().map(|(id, seq)| (id.as_str().to_string(), seq)));
        if rows.len() > most {
            return Err(too_many_rows());
        }
        if ended {
            return Ok(rows);
        }
    }
}

/// Checks `token` for `scope` and reads one page of its changes after the token (all the rows of the scope with no token).
fn read_changes(changes: &PackageChanges, scope: &SyncScope, token: Option<&str>, cap: usize, most: usize) -> Result<Read, DavError> {
    let database = changes.database_id().map_err(|error| query_error(&error))?;
    let horizon = changes.horizon(&scope.collection, &scope.scope_column).map_err(|error| read_error(&error))?;
    // The new token is the number read before the change read (spec 17.2): a commit during the read comes again at the
    // next sync, and none is lost.
    let newest = changes.newest_seq().map_err(|error| query_error(&error))?;
    let after = match token {
        None => None,
        Some(text) => {
            let token = SyncToken::parse(text).ok_or_else(invalid_token)?;
            // A token above the newest number was not given by this database (fix round 1, M1; the core's `AboveSeq`).
            if !token.valid_for(database, &scope.entry, &scope.scope, horizon) || token.seq > newest {
                return Err(invalid_token());
            }
            Some(token.seq)
        }
    };
    let read_limit = cap.saturating_add(1);
    let (collection, column, folder) = (&scope.collection, &scope.scope_column, &scope.scope);
    let Some(after) = after else {
        // A first sync lists the members only: a client with no token knows no member that could be gone. A cut page must
        // end at or above the horizon, else its token would be refused at once: the rows below it come in one page.
        let rows = first_rows(changes, scope, most)?;
        let (events, more) = page(&rows, &[], (false, false), cap, horizon);
        return Ok(Read { database, newest, events, more });
    };
    // No bound on the rest of the last commit: a valid token is at or above the horizon, which is above each `_seq` that no
    // commit gave, so the rest is the rows of one commit, and a page that cut it would lose rows.
    let changed = changes.changed(collection, column, folder, Some(after), read_limit, None).map_err(|error| read_error(&error))?;
    let changed: Vec<(String, u64)> = changed.rows.into_iter().map(|(id, seq)| (id.as_str().to_string(), seq)).collect();
    let departed: Vec<(String, u64)> = changes
        .departed(collection, column, folder, after, read_limit)
        .map_err(|error| read_error(&error))?
        .into_iter()
        .map(|(id, seq)| (id.as_str().to_string(), seq))
        .collect();
    let full = (changed.len() >= read_limit, departed.len() >= read_limit);
    let (events, more) = page(&changed, &departed, full, cap, horizon);
    Ok(Read { database, newest, events, more })
}

/// Spec 17.2: the members since `token` (or all, with no token), the new token, and `truncated` when a limit cut it.
///
/// One answer has at most `limit` (at most 1000) changes, cut on the end of a commit; a cut answer's token is the number
/// of its last change. Each changed row is read again as `user` ([`reread`]): a row that is hidden, soft-deleted or no
/// longer in the folder is gone. A member that a departure and a newer row both name is changed.
///
/// # Errors
/// 403 `valid-sync-token` for a token of another database, entry or scope, a malformed token, a token below the horizon
/// and a token above the newest number; 507 `number-of-matches-within-limits` for a first sync of a folder with more than
/// `maxTreeItems` rows; 503 for a stopped read or a busy writer; 500 for a fault of the storage.
pub async fn sync_collection(
    state: &DavState,
    user: &VerifiedUser,
    entry: &FileEntry,
    scope: &SyncScope,
    token: Option<&str>,
    limit: Option<usize>,
) -> Result<(Vec<SyncMember>, SyncToken, bool), DavError> {
    let changes = changes_of(state)?;
    let cap = limit.unwrap_or(MAX_SCOPE_READ).clamp(1, MAX_SCOPE_READ);
    let first = token.is_none();
    let (read_scope, token, most) = (scope.clone(), token.map(str::to_string), state.settings.max_tree_items);
    let read = blocking(move || read_changes(&changes, &read_scope, token.as_deref(), cap, most)).await?;
    let new_seq = if read.more { read.events.last().map_or(read.newest, |event| event.1) } else { read.newest };
    let new_token = SyncToken { database: read.database, entry: scope.entry.clone(), scope: scope.scope.clone(), seq: new_seq };

    let in_scope: BTreeSet<String> = read.events.iter().filter(|event| event.2).map(|event| event.0.clone()).collect();
    let mut ids: Vec<String> = Vec::new();
    for (id, _, _) in &read.events {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    let rows = reread(state, user, entry, &scope.scope, ids.clone()).await?;
    let db = state.cx.db().clone();
    let (user_id, names_scope) = (user.id.as_str().to_string(), scope.clone());
    let known = blocking(move || known_names(&db, &user_id, &names_scope, ids)).await?;

    let mut members = Vec::new();
    let mut gone = Vec::new();
    let mut keep = Vec::new();
    for row in rows {
        match row {
            Reread::Member { id, name, resource } if in_scope.contains(&id) => {
                let folder = matches!(*resource, Resource::Folder(..));
                if let Some(old) = known.get(&id).filter(|old| **old != (name.clone(), folder)) {
                    gone.push((id.clone(), old.clone()));
                }
                keep.push((id.clone(), (name.clone(), folder)));
                members.push(SyncMember::Changed { id, name, resource });
            }
            // A departure whose row came back to the folder after the end of this page is gone now and changed in a later
            // page. A gone row has the name that `dav` gave this user; with no such name the user never got the member
            // from a sync, and it is left out.
            Reread::Member { id, .. } | Reread::Gone { id } => gone.extend(known.get(&id).cloned().map(|known| (id, known))),
        }
    }
    if !first {
        let changed_names: BTreeSet<Known> = keep.iter().map(|(_, known)| known.clone()).collect();
        let mut seen = BTreeSet::new();
        for (id, (name, folder)) in gone {
            if !changed_names.contains(&(name.clone(), folder)) && seen.insert((name.clone(), folder)) {
                members.push(SyncMember::Gone { id, name, folder });
            }
        }
    }
    let db = state.cx.db().clone();
    let (user_id, names_scope, now) = (user.id.as_str().to_string(), scope.clone(), state.clock.now_ms());
    blocking(move || keep_names(&db, &user_id, &names_scope, keep, now)).await?;
    Ok((members, new_token, read.more))
}

/// Spec 17.3: `"<database id>-<seq>"`: the largest of the newest `_seq` of the rows of the scope, the newest `seq` of its
/// departures, `parent_seq`, and the horizon of the scope. The horizon is in it because after a change with no sequence
/// number (a migration, an uninstall), the rows keep their old `_seq`, and only the number of the database and the horizon
/// move: without the horizon, the ctag would not change, and a client would not sync.
/// A trim that raises the horizon also changes the ctag; the cost is one extra sync REPORT for each client.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage.
pub async fn ctag(state: &DavState, scope: &SyncScope, parent_seq: u64) -> Result<String, DavError> {
    let changes = changes_of(state)?;
    let scope = scope.clone();
    blocking(move || {
        let database = changes.database_id().map_err(|error| query_error(&error))?;
        let newest = changes.newest_in_scope(&scope.collection, &scope.scope_column, &scope.scope).map_err(|error| read_error(&error))?;
        let horizon = changes.horizon(&scope.collection, &scope.scope_column).map_err(|error| read_error(&error))?;
        Ok(format!("{database}-{}", newest.max(parent_seq).max(horizon.unwrap_or(0))))
    })
    .await
}

/// The `getctag` and the `sync-token` property of the folder `folder` of `entry` (spec 17.3): the ctag with the `_seq` of
/// the folder row (the newest number of the scope `id` = folder id, which only that row is in), and the token of the
/// newest number of the database.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage.
pub async fn folder_values(state: &DavState, entry: &FileEntry, folder: &str) -> Result<(String, String), DavError> {
    let changes = changes_of(state)?;
    let scope = SyncScope::of_folder(entry, folder);
    let read_scope = scope.clone();
    let (parent_seq, database, newest) = blocking(move || {
        let parent_seq = changes.newest_in_scope(&read_scope.collection, "id", &read_scope.scope).map_err(|error| read_error(&error))?;
        let database = changes.database_id().map_err(|error| query_error(&error))?;
        let newest = changes.newest_seq().map_err(|error| query_error(&error))?;
        Ok((parent_seq, database, newest))
    })
    .await?;
    let tag = ctag(state, &scope, parent_seq).await?;
    let token = SyncToken { database, entry: scope.entry, scope: scope.scope, seq: newest };
    Ok((tag, token.to_uri()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[(&str, u64)]) -> Vec<(String, u64)> {
        list.iter().map(|(id, seq)| ((*id).to_string(), *seq)).collect()
    }

    fn taken(events: &[Event]) -> Vec<(&str, u64, bool)> {
        events.iter().map(|(id, seq, row)| (id.as_str(), *seq, *row)).collect()
    }

    /// A page is cut on the end of a commit; the first commit is whole also over the cap.
    #[test]
    fn a_page_never_splits_a_commit() {
        let changed = ids(&[("a", 5), ("b", 6), ("c", 6), ("d", 7)]);
        let departed = ids(&[("x", 6)]);
        let (events, more) = page(&changed, &departed, (false, false), 2, None);
        assert_eq!(taken(&events), [("a", 5, true)]);
        assert!(more);
        let (events, more) = page(&changed, &departed, (false, false), 4, None);
        assert_eq!(taken(&events), [("a", 5, true), ("b", 6, true), ("c", 6, true), ("x", 6, false)]);
        assert!(more);
        let (events, more) = page(&changed, &departed, (false, false), 10, None);
        assert_eq!(events.len(), 5);
        assert!(!more);
        let (events, more) = page(&ids(&[("a", 5), ("b", 5), ("c", 5)]), &[], (false, false), 1, None);
        assert_eq!(events.len(), 3, "a commit over the cap is whole");
        assert!(!more);
    }

    /// A list whose read hit its limit ends the page at its last number: the events after it were not read.
    #[test]
    fn a_full_list_bounds_the_page() {
        let changed = ids(&[("a", 5), ("b", 9)]);
        let departed = ids(&[("x", 6), ("y", 7)]);
        let (events, more) = page(&changed, &departed, (false, true), 10, None);
        assert_eq!(taken(&events), [("a", 5, true), ("x", 6, false), ("y", 7, false)]);
        assert!(more, "the departures after 7 were not read");
    }

    /// The rows below the horizon are in the page and do not count, so a cut page ends at or above the horizon (a row at
    /// the horizon counts: a token at the horizon is valid).
    #[test]
    fn a_cut_page_ends_at_or_above_the_horizon() {
        let rows = ids(&[("a", 1), ("b", 2), ("c", 3), ("f", 5), ("d", 8), ("e", 9)]);
        let (events, more) = page(&rows, &[], (false, false), 1, Some(5));
        assert_eq!(taken(&events), [("a", 1, true), ("b", 2, true), ("c", 3, true), ("f", 5, true)]);
        assert!(more);
        let (events, more) = page(&ids(&[("a", 1), ("b", 2)]), &[], (false, false), 1, Some(5));
        assert_eq!(events.len(), 2);
        assert!(!more);
    }
}
