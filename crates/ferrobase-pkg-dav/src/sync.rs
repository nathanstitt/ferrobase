//! The sync token (spec 17.1), `sync-collection` (spec 17.2; plan rulings 12 and dav-3 14) and the ctag (spec 17.3) of a
//! file folder and of a calendar.
//!
//! A scope is one folder: the rows of `items` whose `parent` is the folder id; or one calendar: the rows of the objects
//! collection whose scope column (`objects.parent`) is the calendar id. The core gives the ids of the rows of the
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
//!
//! A calendar's changed rows are read as the user with `find_within` in pages ([`calendar_sync`]; S1, S16): a page of
//! object texts has a byte bound, and the answer body is one buffer of at most `ANSWER_BYTES`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::departures::MAX_SCOPE_READ;
use ferrobase_data::{Expr, QueryError, Scalar, WriteError};
use ferrobase_packages::package_data::PackageChanges;
use rusqlite::OptionalExtension as _;

use crate::auth::server_error;
use crate::caldav::home::{CalendarRef, data_of};
use crate::caldav::query::{ANSWER_BYTES, Asked, Budget, Pages, live_in, response_of, row_propstats, split_data, too_many};
use crate::error::{DavError, Precondition};
use crate::mapping::FileEntry;
use crate::methods::Target;
use crate::methods::lock::Walker;
use crate::object::{ObjectEntry, PAGE_ROWS};
use crate::path::{DavPath, Href};
use crate::resolve::{Reread, Resource, blocking, read_error, reread, text_of};
use crate::state::DavState;
use crate::xml::names::PropName;
use crate::xml::read::PropRequest;
use crate::xml::write::{MsResponse, response_xml};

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

    /// The scope of the calendar `calendar`: (objects collection, `objects.parent`, calendar id) (plan dav-3 ruling 14).
    #[must_use]
    pub fn of_calendar(calendar: &CalendarRef) -> SyncScope {
        let objects = &calendar.entry.objects;
        SyncScope {
            entry: calendar.entry.name.clone(),
            collection: objects.collection.clone(),
            scope_column: objects.parent.clone(),
            scope: calendar.parent_id.clone(),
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

/// What one sync reads in `spawn_blocking`: the database id, the newest number, the horizon of the scope, and the rows
/// and departures of a page.
struct Read {
    database: u64,
    newest: u64,
    horizon: Option<u64>,
    events: Vec<Event>,
    more: bool,
}

impl Read {
    /// The number of the new token when the whole page is answered: the number of the last event of a cut page, else the
    /// newest number read before the change read.
    fn page_seq(&self) -> u64 {
        if self.more { self.events.last().map_or(self.newest, |event| event.1) } else { self.newest }
    }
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
        return Ok(Read { database, newest, horizon, events, more });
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
    Ok(Read { database, newest, horizon, events, more })
}

/// Checks `token` for `scope` and reads one page of its changes (spec 17.2): at most `limit` (at most 1000) changes, cut
/// on the end of a commit (S18).
///
/// # Errors
/// The refusals of [`sync_collection`].
async fn read_page(state: &DavState, scope: &SyncScope, token: Option<&str>, limit: Option<usize>) -> Result<Read, DavError> {
    let changes = changes_of(state)?;
    let cap = limit.unwrap_or(MAX_SCOPE_READ).clamp(1, MAX_SCOPE_READ);
    let (read_scope, token, most) = (scope.clone(), token.map(str::to_string), state.settings.max_tree_items);
    blocking(move || read_changes(&changes, &read_scope, token.as_deref(), cap, most)).await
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
    let first = token.is_none();
    let read = read_page(state, scope, token, limit).await?;
    let new_token = SyncToken { database: read.database, entry: scope.entry.clone(), scope: scope.scope.clone(), seq: read.page_seq() };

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
    scope_values(state, &SyncScope::of_folder(entry, folder), &entry.items).await
}

/// The `getctag` and the `sync-token` property of the calendar `calendar` (spec 17.3; B5): the ctag with the `_seq` of
/// the calendar row, and the token of the newest number of the database. Both are read with full authority (spec 17.3:
/// they show only that something changed).
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage.
pub async fn calendar_values(state: &DavState, calendar: &CalendarRef) -> Result<(String, String), DavError> {
    scope_values(state, &SyncScope::of_calendar(calendar), &calendar.entry.parent.collection).await
}

/// The ctag and the `sync-token` property of `scope`, whose scope row is the row `scope.scope` of `parents`: its `_seq` is
/// the newest number of the scope `id` = scope id of `parents`, which only that row is in.
async fn scope_values(state: &DavState, scope: &SyncScope, parents: &str) -> Result<(String, String), DavError> {
    let changes = changes_of(state)?;
    let (read_scope, parents) = (scope.clone(), parents.to_string());
    let (parent_seq, database, newest) = blocking(move || {
        let parent_seq = changes.newest_in_scope(&parents, "id", &read_scope.scope).map_err(|error| read_error(&error))?;
        let database = changes.database_id().map_err(|error| query_error(&error))?;
        let newest = changes.newest_seq().map_err(|error| query_error(&error))?;
        Ok((parent_seq, database, newest))
    })
    .await?;
    let tag = ctag(state, scope, parent_seq).await?;
    let token = SyncToken { database, entry: scope.entry.clone(), scope: scope.scope.clone(), seq: newest };
    Ok((tag, token.to_uri()))
}

/// The bytes kept free in the answer body for its end: the 507 `response` of a cut answer, the `sync-token` and the end
/// tag.
const TAIL_BYTES: usize = 4096;

/// The most bytes of the responses of a calendar sync answer: `ANSWER_BYTES` less [`TAIL_BYTES`].
const MEMBER_BYTES: usize = ANSWER_BYTES - TAIL_BYTES;

/// The answer body of a calendar sync as it grows (S16): the responses of the members in commit order, with the gone
/// members kept apart until the end (a name that a changed member has is not gone). A commit is never split: past the
/// byte bound, the body goes back to the end of the last whole commit.
struct Answer {
    body: String,
    /// The length of the body before the first response.
    start: usize,
    /// The most bytes of the body with the gone members ([`MEMBER_BYTES`]).
    limit: usize,
    /// The 404 `response` of each gone member: its name and its XML.
    gone: Vec<(String, String)>,
    gone_bytes: usize,
    /// The name of each member in the body, to keep in `_dav_sync_names`.
    keep: Vec<(String, Known)>,
    /// The number of the commit that the last item is of.
    commit: Option<u64>,
    /// The number of the last whole commit, and the sizes of `body`, `gone` and `keep` at its end.
    whole: Option<(u64, usize, usize, usize)>,
    /// True when an item did not fit: the body ends at the last whole commit.
    cut: bool,
}

impl Answer {
    fn new(body: String, limit: usize) -> Answer {
        let start = body.len();
        Answer { body, start, limit, gone: Vec::new(), gone_bytes: 0, keep: Vec::new(), commit: None, whole: None, cut: false }
    }

    /// The bytes that the body holds with the gone members.
    fn size(&self) -> usize {
        self.body.len().saturating_add(self.gone_bytes)
    }

    /// Starts the item of the commit `seq`: the commit before it is whole. False when the answer was cut.
    fn at(&mut self, seq: u64) -> bool {
        if self.cut {
            return false;
        }
        if let Some(commit) = self.commit.filter(|commit| *commit != seq) {
            self.whole = Some((commit, self.body.len(), self.gone.len(), self.keep.len()));
        }
        self.commit = Some(seq);
        true
    }

    /// True when `bytes` more fit; else the answer is cut at the last whole commit.
    fn fits(&mut self, bytes: usize) -> bool {
        if self.size().saturating_add(bytes) <= self.limit {
            return true;
        }
        self.stop();
        false
    }

    /// Cuts the answer at the end of the last whole commit.
    fn stop(&mut self) {
        let (body, gone, keep) = self.whole.map_or((self.start, 0, 0), |(_, body, gone, keep)| (body, gone, keep));
        self.body.truncate(body);
        self.gone.truncate(gone);
        self.gone_bytes = self.gone.iter().map(|(_, part)| part.len()).sum();
        self.keep.truncate(keep);
        self.cut = true;
    }

    /// Adds the response `part` of the member `id` with the name `known`, in the commit of the last [`Answer::at`].
    fn member(&mut self, id: String, known: Known, part: &str) {
        if !self.cut && self.fits(part.len()) {
            self.body.push_str(part);
            self.keep.push((id, known));
        }
    }

    /// Adds the 404 `response` `part` of the gone name `name`, in the commit of the last [`Answer::at`].
    fn gone(&mut self, name: String, part: String) {
        if !self.cut && self.fits(part.len()) {
            self.gone_bytes = self.gone_bytes.saturating_add(part.len());
            self.gone.push((name, part));
        }
    }
}

/// `sync-collection` of the calendar `calendar` (spec 17.2; plan dav-3 ruling 14; S1, S16, S18, S24): the multistatus
/// body with its responses and its `sync-token`, and no end tag.
///
/// 1. The token is checked and one page of changes is read as for a folder: at most `limit` (at most 1000) changes, cut on
///    the end of a commit; a first sync of more than `maxTreeItems` rows is 507 with no token (S18).
/// 2. Each changed row is read again as the user (`as_user`, S1) with `find_within`, in groups of [`PAGE_ROWS`] ids and
///    pages of `PAGE_BYTES` stored bytes (S16): a live row of the calendar is a member; a row that the rules hide, a
///    soft-deleted row and a row of another calendar is gone (404 with the name that the user got before).
/// 3. A member's `getetag` and `calendar-data` are those of its GET (`object_text`; ruling T9-A: no expansion applies in
///    a sync, so a readable row is never 404 because its text does not parse).
/// 4. The body is one buffer of at most `ANSWER_BYTES`. Past it, the answer ends at the end of the last whole commit, with
///    the 507 of RFC 6578 3.6 for the request URI and the token of that commit; with no whole commit at or above the
///    horizon, the REPORT is 507 `number-of-matches-within-limits` with no token.
///
/// # Errors
/// The refusals of [`sync_collection`]; 507 when no whole commit fits; 503 for a stopped read; 500 for a fault of the
/// storage.
pub(crate) async fn calendar_sync(
    target: &Target<'_>,
    calendar: &CalendarRef,
    path_user: &str,
    token: Option<&str>,
    limit: Option<usize>,
    props: Vec<PropName>,
) -> Result<String, DavError> {
    let Target { state, user, root, path, .. } = *target;
    let scope = SyncScope::of_calendar(calendar);
    let first = token.is_none();
    let read = read_page(state, &scope, token, limit).await?;
    let items = calendar_items(&read.events);
    let ids: Vec<String> = items.iter().map(|(_, id, _)| id.clone()).collect();
    let db = state.cx.db().clone();
    let (user_id, names_scope) = (user.id.as_str().to_string(), scope.clone());
    let known = blocking(move || known_names(&db, &user_id, &names_scope, ids)).await?;

    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let (props, data) = split_data(PropRequest::Prop(props), None);
    let data = Arc::new(data);
    let asked = Asked { target, calendar, path_user, objects: &objects, filter: None, data: &data, props: &props, zone: calendar.zone() };
    let gone_href = |name: &str| {
        let path = DavPath::CalObject {
            user: path_user.to_string(),
            entry: calendar.entry.name.clone(),
            parent: calendar.parent_id.clone(),
            href: name.to_string(),
        };
        response_xml(&MsResponse::Status { href: Href::of(root, &path), status: 404, error: None })
    };
    let handle = data_of(state, user)?;
    let mut budget = Budget::of(&state.settings);
    let mut walker = Walker::default();
    let mut answer = Answer::new(crate::xml::write::multistatus_open(), MEMBER_BYTES);
    for group in items.chunks(PAGE_ROWS) {
        let wanted: BTreeSet<String> = group.iter().filter(|(_, _, row)| *row).map(|(_, id, _)| id.clone()).collect();
        let mut parts: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut held = 0usize;
        let mut full = false;
        if !wanted.is_empty() {
            let mut terms = live_in(&objects, &calendar.parent_id);
            terms.push(Expr::In(Box::new(Expr::Field("id".to_string())), wanted.iter().map(|id| Scalar::Text(id.clone())).collect()));
            let mut pages = Pages::new(Expr::And(terms));
            'read: while let Some(rows) = pages.next(&handle, &objects).await? {
                for row in rows {
                    let Some(id) = text_of(&row, "id").map(str::to_string) else { continue };
                    let name = objects.name_of(&row);
                    let path = asked.path_of(&row);
                    // A row whose text this one object cannot give (S33) has no response: it is gone for the user.
                    let Some(propstats) = row_propstats(&asked, &path, row, &mut budget, &mut walker).await? else { continue };
                    let part = response_of(Href::of(root, &path), propstats);
                    held = held.saturating_add(part.len());
                    if answer.size().saturating_add(held) > answer.limit {
                        full = true;
                        break 'read;
                    }
                    parts.insert(id, (name, part));
                }
            }
        }
        for (seq, id, row) in group {
            if !answer.at(*seq) {
                break;
            }
            match parts.remove(id) {
                Some((name, part)) => {
                    // A member whose name changed is gone at its old name too.
                    if let Some(old) = known.get(id).filter(|old| **old != (name.clone(), false)) {
                        answer.gone(old.0.clone(), gone_href(&old.0));
                    }
                    answer.member(id.clone(), (name, false), &part);
                }
                // The read stopped before this row: the answer ends at the last whole commit.
                None if full && *row => answer.stop(),
                None => {
                    if let Some((name, _)) = known.get(id) {
                        answer.gone(name.clone(), gone_href(name));
                    }
                }
            }
        }
        if answer.cut {
            break;
        }
    }
    let (seq, truncated) = if answer.cut {
        // A cut answer's token is the number of its last whole commit; it must be at or above the horizon, else it is
        // refused at once (a first sync whose rows below the horizon do not fit).
        let commit = answer.whole.map(|(commit, ..)| commit);
        match commit.filter(|commit| read.horizon.is_some_and(|horizon| *commit >= horizon)) {
            Some(commit) => (commit, true),
            None => return Err(too_many()),
        }
    } else {
        (read.page_seq(), read.more)
    };
    let Answer { mut body, gone, keep, .. } = answer;
    if !first {
        let changed_names: BTreeSet<&String> = keep.iter().map(|(_, (name, _))| name).collect();
        let mut seen = BTreeSet::new();
        for (name, part) in &gone {
            if !changed_names.contains(name) && seen.insert(name.clone()) {
                body.push_str(part);
            }
        }
    }
    if truncated {
        // RFC 6578 section 3.6: a cut answer names the request URI with 507 and `number-of-matches-within-limits`.
        let error = Some(Precondition::dav("number-of-matches-within-limits"));
        body.push_str(&response_xml(&MsResponse::Status { href: Href::collection(root, path), status: 507, error }));
    }
    let new_token = SyncToken { database: read.database, entry: scope.entry.clone(), scope: scope.scope.clone(), seq };
    body.push_str(&format!("<D:sync-token>{}</D:sync-token>", crate::xml::text::esc(&new_token.to_uri())));
    walker.report("REPORT", &crate::locks::lock_path(path));
    let db = state.cx.db().clone();
    let (user_id, now) = (user.id.as_str().to_string(), state.clock.now_ms());
    blocking(move || keep_names(&db, &user_id, &scope, keep, now)).await?;
    Ok(body)
}

/// The items of a calendar sync in commit order: each id once, with its number and true for a row of the scope (its
/// `_seq`), else false (its last departure). A member that a departure and a newer row both name is a row of the scope.
fn calendar_items(events: &[Event]) -> Vec<(u64, String, bool)> {
    let mut rows: BTreeMap<&String, u64> = BTreeMap::new();
    let mut departed: BTreeMap<&String, u64> = BTreeMap::new();
    for (id, seq, row) in events {
        let list = if *row { &mut rows } else { &mut departed };
        let at = list.entry(id).or_insert(*seq);
        *at = (*at).max(*seq);
    }
    let mut items: Vec<(u64, String, bool)> = rows.iter().map(|(id, seq)| (*seq, (*id).clone(), true)).collect();
    items.extend(departed.iter().filter(|(id, _)| !rows.contains_key(*id)).map(|(id, seq)| (*seq, (*id).clone(), false)));
    items.sort();
    items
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

    /// The items of a calendar sync: each id once, in commit order; a row of the scope wins over its departures, and a
    /// departed id has the number of its last departure.
    #[test]
    fn calendar_items_are_in_commit_order() {
        let events: Vec<Event> = vec![
            ("b".to_string(), 7, true),
            ("a".to_string(), 3, false),
            ("b".to_string(), 4, false),
            ("c".to_string(), 2, false),
            ("c".to_string(), 6, false),
        ];
        let items = calendar_items(&events);
        let got: Vec<(u64, &str, bool)> = items.iter().map(|(seq, id, row)| (*seq, id.as_str(), *row)).collect();
        assert_eq!(got, [(3, "a", false), (6, "c", false), (7, "b", true)]);
    }

    /// Past the byte bound, a calendar sync answer goes back to the end of the last whole commit: the members and the gone
    /// names of the cut commit leave the answer, and the number of the last whole commit is the one of its token.
    #[test]
    fn a_full_answer_ends_on_a_whole_commit() {
        let known = |name: &str| (name.to_string(), false);
        let mut answer = Answer::new("<ms>".to_string(), 4 + 9);
        assert!(answer.at(5));
        answer.member("a".to_string(), known("a.ics"), "AAA");
        answer.gone("x.ics".to_string(), "XXX".to_string());
        assert!(answer.at(6));
        answer.member("b".to_string(), known("b.ics"), "BBB");
        assert!(!answer.cut);
        answer.member("c".to_string(), known("c.ics"), "CCC");
        assert!(answer.cut, "the fourth part is past the bound");
        assert!(!answer.at(7), "a cut answer takes no more");
        assert_eq!(answer.body, "<ms>AAA");
        assert_eq!(answer.gone, [("x.ics".to_string(), "XXX".to_string())]);
        assert_eq!(answer.keep, [("a".to_string(), known("a.ics"))]);
        assert_eq!(answer.whole.map(|(commit, ..)| commit), Some(5));

        let mut first = Answer::new("<ms>".to_string(), 4 + 2);
        assert!(first.at(5));
        first.member("a".to_string(), known("a.ics"), "AAA");
        assert!(first.cut);
        assert_eq!((first.body.as_str(), first.whole), ("<ms>", None), "no whole commit: the REPORT is 507");
    }
}
