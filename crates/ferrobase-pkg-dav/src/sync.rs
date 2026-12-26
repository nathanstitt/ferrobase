//! The sync token (spec 17.1), `sync-collection` (spec 17.2; plan rulings 12 and dav-3 14) and the ctag (spec 17.3) of a
//! file folder, a calendar and an address book. The number of the ctag, of the `sync-token` property and of the token of
//! a whole answer is computed as the user (`crate::seen`; plan dav-4, Task 4b).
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
//! name changed also gets a 404 for its old name. A listing (a `PROPFIND` with `Depth: 1`, a query, a multiget) keeps
//! the names that it gives too (`note_listed`; Task 4b fix round 1, I3). A gone row with no stored name for the user
//! is left out: the user never got it from a sync or a listing, and a name read now could be the name of a row that the
//! user cannot read, or of another member.
//!
//! A page of a sync counts only the changes that the user sees (`crate::seen`; Task 4b fix round 1, I1): the token of a
//! cut page is the number of the commit of its last change that the user sees, so it tells nothing of the other rows.
//!
//! A calendar's changed rows are read as the user with `find_within` in pages (`calendar_sync`; S1, S16): a page of
//! object texts has a byte bound, and the answer body is one buffer within `maxAnswerBytes`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrobase_auth::basic::VerifiedUser;
use ferrobase_data::departures::MAX_SCOPE_READ;
use ferrobase_data::{Expr, QueryError, Scalar, WriteError};
use ferrobase_packages::package_data::PackageChanges;
use rusqlite::OptionalExtension as _;

use crate::auth::server_error;
use crate::caldav::home::CalendarRef;
use crate::caldav::query::{Asked, Budget, By, Pages, live_in, response_of, split_data};
use crate::carddav::home::BookRef;
use crate::carddav::query::{AnyAsked, CardAsked, split_address_data};
use crate::error::{DavError, Precondition};
use crate::mapping::FileEntry;
use crate::methods::Target;
use crate::methods::lock::Walker;
use crate::names::HookCheck;
use crate::object::{ObjectEntry, PAGE_ROWS};
use crate::parent::data_of;
use crate::path::{DavPath, Href};
use crate::resolve::{Reread, Resource, blocking, read_error, reread, text_of};
use crate::seen::{Checker, Flag, ScopeKind, user_seq};
use crate::state::DavState;
use crate::xml::names::PropName;
use crate::xml::read::PropRequest;
use crate::xml::write::{MsResponse, PropStat, PropValue, response_xml};

/// The `Retry-After` of a sync that can check no commit whole in the bound of the read hook refusals
/// (`crate::seen::HOOK_REFUSALS`), in seconds.
const HOOK_BOUND_RETRY_AFTER: u64 = 30;

/// The text before the parts of a token.
const PREFIX: &str = "urn:ferrobase:dav:sync:";

/// `urn:ferrobase:dav:sync:<database id>:<entry>:<scope id>:<seq>` **\[hard\]**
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

    /// The scope of the address book `book`: (objects collection, `objects.parent`, book id) (plan dav-4, Task 4).
    #[must_use]
    pub fn of_book(book: &BookRef) -> SyncScope {
        let objects = &book.entry.objects;
        SyncScope {
            entry: book.entry.name.clone(),
            collection: objects.collection.clone(),
            scope_column: objects.parent.clone(),
            scope: book.parent_id.clone(),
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
pub(crate) fn query_error(error: &QueryError) -> DavError {
    if matches!(error, QueryError::Stopped) {
        return DavError::Busy { retry_after: 1 };
    }
    tracing::error!(event = "dav_sync_read_failed", error = %error, "a read of the sequence numbers failed");
    server_error()
}

/// The change handle of the package; 500 when the binary gave none.
pub(crate) fn changes_of(state: &DavState) -> Result<PackageChanges, DavError> {
    state.cx.changes().ok_or_else(|| {
        tracing::error!(event = "dav_no_data", "the binary gave the package no change handle");
        server_error()
    })
}

/// One change of a scope: the row id, its sequence number, and true for a row of the scope (false: a departure).
pub(crate) type Event = (String, u64, bool);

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
pub(crate) type Known = (String, bool);

/// The names that `dav` gave `user` for the rows `ids` of `scope`.
pub(crate) fn known_names(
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
    write_names(db, user, scope, members, now).map_err(|error| {
        if matches!(error, WriteError::Busy) {
            return DavError::Busy { retry_after: 1 };
        }
        tracing::error!(event = "dav_sync_names_failed", code = error.code(), "the names of a sync answer cannot be kept");
        server_error()
    })
}

/// The upsert of [`keep_names`]: no write for no member.
pub(crate) fn write_names(
    db: &ferrobase_data::package_scope::PackageDb,
    user: &str,
    scope: &SyncScope,
    members: Vec<(String, Known)>,
    now: i64,
) -> Result<(), WriteError> {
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
}

/// The members of `listed` whose name `known` does not keep (a new member, or a new name), each id once.
pub(crate) fn new_names(listed: Vec<(String, Known)>, known: &BTreeMap<String, Known>) -> Vec<(String, Known)> {
    let mut ids = BTreeSet::new();
    listed.into_iter().filter(|(id, name)| known.get(id) != Some(name) && ids.insert(id.clone())).collect()
}

/// Keeps the names of the members `listed` of a `PROPFIND` with `Depth: 1` of the collection of `target`, in a task
/// (`crate::names`). An object row with no stored text is kept only when its `read` hook passes it (Task 4b fix round 5,
/// B1): the listing shows its href, but not its text.
pub(crate) fn note_listing(target: &Target<'_>, listed: &[(DavPath, Resource)]) {
    let Some((scope, names, objects)) = listed_names(target.resource, listed) else { return };
    let check = objects
        .map(|entry| {
            let rows = listed
                .iter()
                .filter_map(|(_, member)| match member {
                    Resource::CalObject(_, row) | Resource::Card(_, row) if entry.raw_of(row).is_empty() => {
                        Some((text_of(row, "id")?.to_string(), row.clone()))
                    }
                    _ => None,
                })
                .collect();
            HookCheck { state: target.state.clone(), user: target.user.clone(), mapping: target.mapping.clone(), entry, rows }
        })
        .filter(|check| !check.rows.is_empty());
    let (state, user) = (target.state, target.user);
    state.names.note(state.cx.db(), user.id.as_str(), &scope, names, check, state.clock.now_ms());
}

/// The scope of a listing, the names of its members by id, and the object entry of a calendar or a book.
type Listing = (SyncScope, Vec<(String, Known)>, Option<ObjectEntry>);

/// The [`Listing`] of the members `listed` of a `PROPFIND` with `Depth: 1` of `resource`: a folder, a calendar or an
/// address book has a scope; another collection has none.
fn listed_names(resource: &Resource, listed: &[(DavPath, Resource)]) -> Option<Listing> {
    let scope = match resource {
        Resource::Folder(entry, row) => SyncScope::of_folder(entry, text_of(row, "id")?),
        Resource::Calendar(calendar) => SyncScope::of_calendar(calendar),
        Resource::Book(book) => SyncScope::of_book(book),
        _ => return None,
    };
    let objects = match resource {
        Resource::Calendar(calendar) => Some(ObjectEntry::of_calendar(&calendar.entry)),
        Resource::Book(book) => Some(ObjectEntry::of_book(&book.entry)),
        _ => None,
    };
    let names = listed
        .iter()
        .filter_map(|(path, member)| {
            let (row, folder) = match member {
                Resource::Folder(_, row) => (row, true),
                Resource::File(_, row, _) | Resource::CalObject(_, row) | Resource::Card(_, row) => (row, false),
                _ => return None,
            };
            let name = match (path, &objects) {
                (DavPath::Files { names, .. }, _) => names.last()?.clone(),
                (_, Some(objects)) => objects.name_of(row),
                _ => return None,
            };
            Some((text_of(row, "id")?.to_string(), (name, folder)))
        })
        .collect();
    Some((scope, names, objects))
}

/// Keeps the names of the members of `scope` that a listing gave `user` (Task 4b fix rounds 1 and 2, I3), in a task that
/// the listing does not wait for (`crate::names`). A query and a multiget give only the members that they answer.
pub(crate) fn note_listed(state: &DavState, user: &VerifiedUser, scope: &SyncScope, listed: Vec<(String, Known)>) {
    state.names.note(state.cx.db(), user.id.as_str(), scope, listed, None, state.clock.now_ms());
}

/// What one sync reads in `spawn_blocking`: the database id, the newest number, the horizon of the scope, and the rows
/// and departures of a page.
struct Read {
    database: u64,
    newest: u64,
    horizon: Option<u64>,
    /// The number of the token of the request (0 with no token).
    from: u64,
    events: Vec<Event>,
    more: bool,
}

impl Read {
    /// The number of the new token when the whole page is answered: the number of the last event of a cut page (at least
    /// the horizon, so that the token is valid), else the newest number read before the change read.
    fn page_seq(&self) -> u64 {
        if self.more { self.events.last().map_or(self.newest, |event| event.1).max(self.horizon.unwrap_or(0)) } else { self.newest }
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

/// Checks `token` for `scope` and reads one page of at most about `cap` of its changes after the token (all the rows of
/// the scope with no token, at most `most`).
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
    let Some(after) = after else {
        // A first sync lists the members only: a client with no token knows no member that could be gone. A cut page must
        // end at or above the horizon, else its token would be refused at once: the rows below it come in one page. Each
        // row comes here (at most `most`); [`seen_cut`] cuts the page.
        let rows = first_rows(changes, scope, most)?;
        let (events, more) = page(&rows, &[], (false, false), most, horizon);
        return Ok(Read { database, newest, horizon, from: 0, events, more });
    };
    let (events, more) = changes_after(changes, scope, after, cap, horizon)?;
    Ok(Read { database, newest, horizon, from: after, events, more })
}

/// One page of at most about `cap` changes of `scope` after the number `after`, cut on the end of a commit, and true when
/// changes are left for a later page.
fn changes_after(
    changes: &PackageChanges,
    scope: &SyncScope,
    after: u64,
    cap: usize,
    horizon: Option<u64>,
) -> Result<(Vec<Event>, bool), DavError> {
    let read_limit = cap.saturating_add(1);
    let (collection, column, folder) = (&scope.collection, &scope.scope_column, &scope.scope);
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
    Ok(page(&changed, &departed, full, cap, horizon))
}

/// Checks `token` for `scope` and reads one page of its changes (spec 17.2): at most `limit` (at most 1000) changes that
/// `user` sees, cut on the end of a commit (S18; Task 4b fix round 1, I1). The changes are read in pages of
/// [`MAX_SCOPE_READ`] and checked as the user (`crate::seen`); a page with too few changes that the user sees is read on
/// in the same request, at most to `maxTreeItems` changes. A cut page ends at the commit of its last change that the user
/// sees, so its token tells nothing of the other changes; past the bound with no such change, it ends at the last
/// change read.
///
/// # Errors
/// The refusals of [`sync_collection`]; 500 for a fault of a hook call. Past the bound of the hook refusals
/// (`crate::seen::HOOK_REFUSALS`) the page ends at the last commit that was checked whole, and a row that is not checked
/// is never counted (Task 4b fix round 3). The first commit of the page is checked whole past that bound, when it has at
/// most `maxTreeItems` events (fix round 4); 503 `busy` with `Retry-After` when no commit was checked whole.
async fn read_page(
    state: &DavState,
    user: &VerifiedUser,
    kind: ScopeKind<'_>,
    scope: &SyncScope,
    token: Option<&str>,
    limit: Option<usize>,
) -> Result<Read, DavError> {
    let cap = limit.unwrap_or(MAX_SCOPE_READ).clamp(1, MAX_SCOPE_READ);
    let most = state.settings.max_tree_items;
    let changes = changes_of(state)?;
    let (read_scope, token) = (scope.clone(), token.map(str::to_string));
    let mut read = blocking(move || read_changes(&changes, &read_scope, token.as_deref(), MAX_SCOPE_READ, most)).await?;
    let mut checker = Checker::new(state, user, kind, scope);
    let mut seen: Vec<bool> = Vec::with_capacity(read.events.len());
    let mut bounded = false;
    // The first commit of the page is checked whole, past the bound of the hook refusals, so that each page gets past
    // at least one commit (Task 4b fix round 4). Its bound is `maxTreeItems`: a larger one is checked in the bound. Each
    // row at or below the horizon is checked whole too (fix round 5, B2): a first sync gives them in one page, as a token
    // below the horizon is not valid, and `first_rows` refuses more than `maxTreeItems` rows.
    let below = read.horizon.map_or(0, |horizon| read.events.iter().take_while(|event| event.1 <= horizon).count());
    let first = first_commit(&read.events).max(below);
    if first <= most {
        for group in read.events[..first].to_vec().chunks(PAGE_ROWS) {
            let flags = checker.whole_flags(group).await?;
            seen.extend(flags.into_iter().map(|flag| flag == Flag::Seen));
        }
    }
    loop {
        while seen.len() < read.events.len() {
            let end = seen.len().saturating_add(PAGE_ROWS).min(read.events.len());
            let group = read.events[seen.len()..end].to_vec();
            let flags = checker.flags(&group, false).await?;
            // A row past the bound of the hook refusals (a work bound of one request) is not checked, and it is never
            // counted as seen or as hidden. The page ends at the last commit that was checked whole: a cut page, so the
            // client asks again and gets further (Task 4b fix round 3). With no such commit (a first commit of more than
            // `maxTreeItems` events), the sync fails closed.
            if let Some(offset) = flags.iter().position(|flag| *flag == Flag::Unchecked) {
                let Some(keep) = bound_cut(&read.events, seen.len().saturating_add(offset), read.horizon) else {
                    tracing::warn!(event = "dav_sync_hook_bound", "a sync can check no commit in the bound of the read hook refusals");
                    return Err(DavError::Busy { retry_after: HOOK_BOUND_RETRY_AFTER });
                };
                seen.extend(flags.into_iter().map(|flag| flag == Flag::Seen));
                seen.truncate(keep);
                read.events.truncate(keep);
                read.more = true;
                bounded = true;
                break;
            }
            seen.extend(flags.into_iter().map(|flag| flag == Flag::Seen));
        }
        if bounded {
            break;
        }
        let count = seen.iter().filter(|seen| **seen).count();
        let Some(after) = read.events.last().map(|event| event.1).filter(|_| read.more && count < cap && read.events.len() < most) else {
            break;
        };
        let (changes, read_scope, horizon) = (changes_of(state)?, scope.clone(), read.horizon);
        let (events, more) = blocking(move || changes_after(&changes, &read_scope, after, MAX_SCOPE_READ, horizon)).await?;
        read.events.extend(events);
        read.more = more;
    }
    let (keep, more) = seen_cut(&read.events, &seen, cap, read.horizon, read.more);
    read.events.truncate(keep);
    read.more = more;
    Ok(read)
}

/// The number of the events of the first commit of `events` (0 with no event).
fn first_commit(events: &[Event]) -> usize {
    events.first().map_or(0, |first| events.iter().take_while(|event| event.1 == first.1).count())
}

/// The end of a page whose event `unchecked` was not checked (the bound of the hook refusals; Task 4b fix round 3): the
/// start of the commit of that event, so each commit before it was checked whole. `None` when no commit was checked
/// whole, or when that commit is at or below `floor` (the horizon): the token of the page is at least the horizon
/// (`Read::page_seq`), so a page must hold each event at or below it (fix round 5, B2).
fn bound_cut(events: &[Event], unchecked: usize, floor: Option<u64>) -> Option<usize> {
    let seq = events.get(unchecked)?.1;
    let start = events[..unchecked].iter().rposition(|event| event.1 != seq).map_or(0, |index| index + 1);
    start.checked_sub(1)?;
    floor.is_none_or(|floor| seq > floor).then_some(start)
}

/// The cut of the events of a read (Task 4b fix round 1, I1): `seen` flags each event that the user sees, and only those
/// count to `cap`. The page is cut on the end of a commit; its first commit with a counted event is whole, and the events
/// below `floor` (the horizon) do not count. A page that is cut, or after which changes are left (`more`), ends at the
/// commit of its last event that the user sees, so its token is a number that the user sees (with no such event: at the
/// last event, past the bound of the read). Gives the number of events of the page and true when changes are left.
fn seen_cut(events: &[Event], seen: &[bool], cap: usize, floor: Option<u64>, more: bool) -> (usize, bool) {
    let mut counted = 0usize;
    let mut index = 0;
    let mut last_seen = None;
    let mut cut = false;
    while index < events.len() {
        let seq = events[index].1;
        let end = events[index..].iter().position(|event| event.1 != seq).map_or(events.len(), |offset| index + offset);
        let old = floor.is_some_and(|floor| seq < floor);
        let count = seen.get(index..end).map_or(0, |flags| flags.iter().filter(|seen| **seen).count());
        if !old && counted > 0 && counted.saturating_add(count) > cap {
            cut = true;
            break;
        }
        if !old {
            counted = counted.saturating_add(count);
        }
        if count > 0 {
            last_seen = Some(end);
        }
        index = end;
    }
    if !cut && !more {
        return (events.len(), false);
    }
    (last_seen.unwrap_or(index), true)
}

/// The number of the token of a whole sync answer (spec 17.2, 17.3): the number of the `sync-token` property (`user`), at
/// most the newest number that the change read began at (`newest`), so that a commit during the read comes again at the
/// next sync. Past the bound of the hook refusals the property can be below the number of the token of the request
/// (`from`; Task 4b fix rounds 3 and 4). Then the token is the number of the last event of the page (`last`; each event
/// of a whole page was checked, as for the token of a cut page), at least `from` and at most `newest`: a token that goes
/// back, or that stays at `from`, would read the same commits again.
fn whole_seq(user: u64, newest: u64, from: u64, last: u64) -> u64 {
    let user = user.min(newest);
    if user >= from { user } else { last.max(from).min(newest) }
}

/// Spec 17.2: the members since `token` (or all, with no token), the new token, and `truncated` when a limit cut it.
///
/// One answer has at most `limit` (at most 1000) changes, cut on the end of a commit; a cut answer's token is the number
/// of its last change. Each changed row is read again as `user` (`reread`): a row that is hidden, soft-deleted or no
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
    let read = read_page(state, user, ScopeKind::Folder(entry), scope, token, limit).await?;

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
                    gone.push((old.clone(), id.clone()));
                }
                keep.push((id.clone(), (name.clone(), folder)));
                members.push(SyncMember::Changed { id, name, resource });
            }
            // A departure whose row came back to the folder after the end of this page is gone now and changed in a later
            // page. A gone row has the name that `dav` gave this user; with no such name the user never got the member
            // from a sync, and it is left out.
            Reread::Member { id, .. } | Reread::Gone { id } => gone.extend(known.get(&id).cloned().map(|known| (known, id))),
        }
    }
    for ((name, folder), id) in gone_to_send(first, &keep, gone) {
        members.push(SyncMember::Gone { id, name, folder });
    }
    let db = state.cx.db().clone();
    let (user_id, names_scope, now) = (user.id.as_str().to_string(), scope.clone(), state.clock.now_ms());
    blocking(move || keep_names(&db, &user_id, &names_scope, keep, now)).await?;
    let seq = answer_seq(state, user, ScopeKind::Folder(entry), scope, &entry.items, &read, None).await?;
    Ok((members, token_of(&read, scope, seq), read.more))
}

/// The number of the token of a sync answer (spec 17.2, 17.3; Task 4b). A cut answer has the number of its last cut point
/// (`cut`, the commit of a cut of the bytes) or of its last event (a cut page). A whole answer has the number of the
/// `sync-token` property ([`crate::seen::user_seq`], read after the names of the answer are kept), so a client that
/// compares the two is done; it is at most the newest number that the change read began at, so that a commit during the
/// read comes again at the next sync. A sync from it lists each change that the user sees after it: such a change has a
/// higher number.
async fn answer_seq(
    state: &DavState,
    user: &VerifiedUser,
    kind: ScopeKind<'_>,
    scope: &SyncScope,
    parents: &str,
    read: &Read,
    cut: Option<u64>,
) -> Result<u64, DavError> {
    if let Some(commit) = cut {
        return Ok(commit);
    }
    if read.more {
        return Ok(read.page_seq());
    }
    let (_, seq) = user_seq(state, user, kind, scope, parents).await?;
    let last = read.events.last().map_or(read.from, |event| event.1);
    Ok(whole_seq(seq, read.newest, read.from, last))
}

/// The `getctag` and the `sync-token` property of the folder `folder` of `entry` for the user of `target` (spec 17.3;
/// Task 4b): see [`scope_values`]. The scope row is the folder row.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage.
pub(crate) async fn folder_values(target: &Target<'_>, entry: &FileEntry, folder: &str) -> Result<(String, String), DavError> {
    scope_values(target, ScopeKind::Folder(entry), &SyncScope::of_folder(entry, folder), &entry.items).await
}

/// The `getctag` and the `sync-token` property of the calendar `calendar` for the user of `target` (spec 17.3; B5; Task
/// 4b): see [`scope_values`]. The scope row is the calendar row.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or of a hook call.
pub(crate) async fn calendar_values(target: &Target<'_>, calendar: &CalendarRef) -> Result<(String, String), DavError> {
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let kind = ScopeKind::Objects(&objects, target.mapping);
    scope_values(target, kind, &SyncScope::of_calendar(calendar), &calendar.entry.parent.collection).await
}

/// The `getctag` and the `sync-token` property of the address book `book` for the user of `target` (spec 17.3; Task 4b):
/// see [`scope_values`]. The scope row is the book row.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or of a hook call.
pub(crate) async fn book_values(target: &Target<'_>, book: &BookRef) -> Result<(String, String), DavError> {
    let objects = ObjectEntry::of_book(&book.entry);
    let kind = ScopeKind::Objects(&objects, target.mapping);
    scope_values(target, kind, &SyncScope::of_book(book), &book.entry.parent.collection).await
}

/// Spec 17.3: the ctag `"<database id>-<seq>"` and the `sync-token` property of `scope` (the token of the same `seq`),
/// whose scope row is the row `scope.scope` of `parents`. `seq` is computed as the user ([`crate::seen::user_seq`]): the
/// largest of the newest change of the scope that the user sees, the `_seq` of the scope row, and the horizon of the
/// scope. A change of a row that the user cannot read and never got does not move them.
///
/// The horizon is in it because after a change with no sequence number (a migration, an uninstall), the rows keep their
/// old `_seq`, and only the number of the database and the horizon move: without the horizon, the ctag would not change,
/// and a client would not sync. A trim that raises the horizon also changes the ctag; the cost is one extra sync REPORT
/// for each client. A sync answer that is not cut has the same token (`answer_seq`).
async fn scope_values(target: &Target<'_>, kind: ScopeKind<'_>, scope: &SyncScope, parents: &str) -> Result<(String, String), DavError> {
    let (database, seq) = user_seq(target.state, target.user, kind, scope, parents).await?;
    let token = SyncToken { database, entry: scope.entry.clone(), scope: scope.scope.clone(), seq };
    Ok((format!("{database}-{seq}"), token.to_uri()))
}

/// The `sync-token` element of `token`.
fn token_xml(token: &SyncToken) -> String {
    format!("<D:sync-token>{}</D:sync-token>", crate::xml::text::esc(&token.to_uri()))
}

/// The end tag of a multistatus, which `multistatus_close` adds.
const END_TAG: &str = "</D:multistatus>";

/// The bytes kept free in the answer body for its end (final review A, M8): the 507 `response` of a cut answer
/// (`cut_part`, with the request href that the client chose), the widest `sync-token` of the scope (`widest`, at the
/// largest number) and the end tag.
fn tail_bytes(cut_part: &str, widest: &SyncToken) -> usize {
    cut_part.len().saturating_add(token_xml(widest).len()).saturating_add(END_TAG.len())
}

/// Where a response of a calendar sync goes ([`Answer::place`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// It fits in the bound.
    Fits,
    /// It does not fit, and the answer is cut at the end of its last cut point.
    Cut,
    /// It does not fit, and the answer has no cut point: it is added in its short form (ruling T9c-A).
    Over,
}

/// The answer body of a calendar sync as it grows (S16, ruling T9c-A): the responses of the members in commit order,
/// with the gone members kept apart until the end (a name that a changed member has is not gone). A commit is never
/// split. Past the byte bound the answer goes back to its last cut point (the end of a whole commit at or above the
/// horizon, so its token is valid); with no cut point the commit is answered whole, and each member past the bound has
/// its short form (only `getetag` and a 404 `calendar-data`, see [`short_form`]).
struct Answer {
    body: String,
    /// The most bytes of the responses: `maxAnswerBytes` less [`tail_bytes`].
    limit: usize,
    /// The 404 `response` of each gone member: its name and its XML.
    gone: Vec<(Known, String)>,
    gone_bytes: usize,
    /// The name of each member in the body, to keep in `_dav_sync_names`.
    keep: Vec<(String, Known)>,
    /// The last cut point: the number of its commit, and the sizes of `body`, `gone` and `keep` at its end.
    cut_point: Option<(u64, usize, usize, usize)>,
    /// True when the answer went back to its cut point.
    cut: bool,
}

impl Answer {
    fn new(body: String, limit: usize) -> Answer {
        Answer { body, limit, gone: Vec::new(), gone_bytes: 0, keep: Vec::new(), cut_point: None, cut: false }
    }

    /// The bytes that the body holds with the gone members.
    fn size(&self) -> usize {
        self.body.len().saturating_add(self.gone_bytes)
    }

    /// The end of the commit `seq`: a cut point when `valid` (its token would be valid).
    fn commit_end(&mut self, seq: u64, valid: bool) {
        if valid {
            self.cut_point = Some((seq, self.body.len(), self.gone.len(), self.keep.len()));
        }
    }

    /// Where `bytes` more go. On [`Place::Cut`] the answer is back at its cut point.
    fn place(&mut self, bytes: usize) -> Place {
        if self.size().saturating_add(bytes) <= self.limit {
            return Place::Fits;
        }
        let Some((_, body, gone, keep)) = self.cut_point else { return Place::Over };
        self.body.truncate(body);
        self.gone.truncate(gone);
        self.gone_bytes = self.gone.iter().map(|(_, part)| part.len()).sum();
        self.keep.truncate(keep);
        self.cut = true;
        Place::Cut
    }

    /// Adds the response `part` of the member `id` with the name `known`.
    fn member(&mut self, id: String, known: Known, part: &str) {
        self.body.push_str(part);
        self.keep.push((id, known));
    }

    /// Adds the 404 `response` `part` of the gone name `name`. False when the answer was cut.
    fn gone(&mut self, name: String, part: String) -> bool {
        if self.place(part.len()) == Place::Cut {
            return false;
        }
        self.gone_bytes = self.gone_bytes.saturating_add(part.len());
        self.gone.push(((name, false), part));
        true
    }
}

/// The propstats of a member past the bound with no cut point (ruling T9c-A; S16): its `getetag` (200) when it was asked,
/// and a fixed 404 data property (`calendar-data` or `address-data`) when that was asked (`data`). Each other property is
/// left out, so the response has a small fixed size. The client gets the text with a multiget.
fn short_form(propstats: Vec<PropStat>, data: Option<PropName>) -> Vec<PropStat> {
    let etag_name = PropName::dav("getetag");
    let etag = propstats
        .into_iter()
        .filter(|propstat| propstat.status == 200)
        .flat_map(|propstat| propstat.props)
        .find(|(name, _)| *name == etag_name);
    let mut short: Vec<PropStat> = etag.into_iter().map(|prop| PropStat { status: 200, props: vec![prop], error: None }).collect();
    if let Some(data) = data {
        short.push(PropStat { status: 404, props: vec![(data, PropValue::Empty)], error: None });
    }
    short
}

/// The gone members that an answer sends (spec 17.2): none in a first sync (the client knows no member); else each gone
/// name once, and no name that a changed member of the answer (`kept`) has.
fn gone_to_send<T>(first: bool, kept: &[(String, Known)], gone: Vec<(Known, T)>) -> Vec<(Known, T)> {
    if first {
        return Vec::new();
    }
    let changed: BTreeSet<&Known> = kept.iter().map(|(_, known)| known).collect();
    let mut seen = BTreeSet::new();
    gone.into_iter().filter(|(known, _)| !changed.contains(known) && seen.insert(known.clone())).collect()
}

/// The token of `scope` at `seq`, of the database that `read` read.
fn token_of(read: &Read, scope: &SyncScope, seq: u64) -> SyncToken {
    SyncToken { database: read.database, entry: scope.entry.clone(), scope: scope.scope.clone(), seq }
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
///    a sync, so a readable row is never 404 because its text does not parse). A row that a `read` hook refuses is gone; a
///    `read` hook that fails fails the REPORT (500 with an error id, no new token): the client keeps its copy and its
///    token, and asks again (final review A, I1).
/// 4. The commits are read one at a time in commit order, so a cut is always at the end of a commit that was read whole.
///    The body is one buffer within `maxAnswerBytes`. Past it, the answer goes back to the end of the last whole commit
///    at or above the horizon, with the 507 of RFC 6578 3.6 for the request URI and the token of that commit. With no
///    such commit (the first commit of a token sync, or the rows of a first sync up to the first commit at or above the
///    horizon), the commits are answered whole and each member past the bound has only its href, `getetag` and a 404
///    `calendar-data` (ruling T9c-A), with no other asked property: the token covers them, and the client gets their
///    texts by `calendar-multiget`. So each answer makes progress; its short forms are a few hundred bytes each, at most
///    1000 (a page) or `maxTreeItems` of them.
/// 5. A row that left the calendar at or below the token of a cut answer and came back above it is not gone in that
///    answer: the next sync gives it as changed.
/// 6. `row_propstats` takes nothing from the expansion budget here: a sync has no filter, and its `calendar-data` is the
///    plain text (no `expand`, no `limit-recurrence-set`: `split_data` gives the default request), so no 507 of the
///    budget can come.
///
/// # Errors
/// The refusals of [`sync_collection`]; 503 for a stopped read; 500 for a fault of the storage; 500 with an error id for
/// a failed `read` hook.
pub(crate) async fn calendar_sync(
    target: &Target<'_>,
    calendar: &CalendarRef,
    path_user: &str,
    token: Option<&str>,
    limit: Option<usize>,
    props: Vec<PropName>,
) -> Result<String, DavError> {
    let objects = ObjectEntry::of_calendar(&calendar.entry);
    let (props, data) = split_data(PropRequest::Prop(props), None);
    let wants_data = data.is_some();
    let data = Arc::new(data);
    let asked = AnyAsked::Calendar(Asked {
        by: By::Sync,
        target,
        calendar,
        path_user,
        objects: &objects,
        filter: None,
        data: &data,
        props: &props,
        zone: calendar.zone(),
    });
    object_sync(&asked, &SyncScope::of_calendar(calendar), &calendar.entry.parent.collection, token, limit, wants_data).await
}

/// `sync-collection` of the address book `book` (spec 17.2; plan dav-4, Task 4; S1, S16, S18), as [`calendar_sync`]:
/// the scope is (objects collection, `objects.parent`, book id); a member's `getetag` and `address-data` are those of its
/// GET (`carddav::query::card_propstats`: a text that does not parse gives its GET bytes, ruling T9-A); a failed `read`
/// hook fails the REPORT with no token (FR-1); past `maxAnswerBytes` the answer is cut on a whole commit, or with no cut
/// point a member has the short form with a 404 `address-data` (ruling T9c-A).
///
/// # Errors
/// As [`calendar_sync`].
pub(crate) async fn book_sync(
    target: &Target<'_>,
    book: &BookRef,
    path_user: &str,
    token: Option<&str>,
    limit: Option<usize>,
    props: Vec<PropName>,
) -> Result<String, DavError> {
    let objects = ObjectEntry::of_book(&book.entry);
    let (props, data) = split_address_data(PropRequest::Prop(props), None);
    let wants_data = data.is_some();
    let data = Arc::new(data);
    let asked =
        AnyAsked::Book(CardAsked { by: By::Sync, target, book, path_user, objects: &objects, filter: None, data: &data, props: &props });
    object_sync(&asked, &SyncScope::of_book(book), &book.entry.parent.collection, token, limit, wants_data).await
}

/// The sync of the objects of a calendar or a book (`asked`) in `scope`, whose scope row is a row of `parents`, as
/// [`calendar_sync`] tells. `wants_data` is true when the request asks for the data property.
async fn object_sync(
    asked: &AnyAsked<'_>,
    scope: &SyncScope,
    parents: &str,
    token: Option<&str>,
    limit: Option<usize>,
    wants_data: bool,
) -> Result<String, DavError> {
    let Target { state, user, root, path, mapping, .. } = *asked.target();
    let first = token.is_none();
    let objects = asked.objects();
    let kind = ScopeKind::Objects(objects, mapping);
    let read = read_page(state, user, kind, scope, token, limit).await?;
    let items = calendar_items(&read.events);
    let ids: Vec<String> = items.iter().map(|(_, id, _)| id.clone()).collect();
    let db = state.cx.db().clone();
    let (user_id, names_scope) = (user.id.as_str().to_string(), scope.clone());
    let known = blocking(move || known_names(&db, &user_id, &names_scope, ids)).await?;

    let data_name = wants_data.then(|| asked.data_name());
    let gone_href =
        |name: &str| response_xml(&MsResponse::Status { href: Href::of(root, &asked.path_named(name)), status: 404, error: None });
    let handle = data_of(state, user)?;
    let mut budget = Budget::of(&state.settings);
    let mut walker = Walker::default();
    // RFC 6578 section 3.6: a cut answer names the request URI with 507 and `number-of-matches-within-limits`.
    let error = Some(Precondition::dav("number-of-matches-within-limits"));
    let cut_part = response_xml(&MsResponse::Status { href: Href::collection(root, path), status: 507, error });
    let limit = state.settings.max_answer_bytes.saturating_sub(tail_bytes(&cut_part, &token_of(&read, scope, u64::MAX)));
    let mut answer = Answer::new(crate::xml::write::multistatus_open(), limit);
    'commits: for commit in items.chunk_by(|a, b| a.0 == b.0) {
        let Some(&(seq, ..)) = commit.first() else { continue };
        let rows: Vec<&String> = commit.iter().filter(|(_, _, row)| *row).map(|(_, id, _)| id).collect();
        let mut members: BTreeSet<String> = BTreeSet::new();
        // True when the commit gives the user a response: only such a commit is a cut point, so the token of a cut answer
        // is a number that the user sees (Task 4b fix round 1, I1).
        let mut answered = false;
        for group in rows.chunks(PAGE_ROWS) {
            let mut terms = live_in(objects, asked.parent_id());
            terms.push(Expr::In(Box::new(Expr::Field("id".to_string())), group.iter().map(|id| Scalar::Text((*id).clone())).collect()));
            let mut pages = Pages::new(Expr::And(terms));
            while let Some(page) = pages.next(&handle, objects).await? {
                for row in page {
                    let Some(id) = text_of(&row, "id").map(str::to_string) else { continue };
                    let name = objects.name_of(&row);
                    let path = asked.path_of(&row);
                    // A row that a `read` hook refuses (S33) has no response: it is gone for the user. A failed hook
                    // fails the REPORT (`By::Sync`): a readable row is never sent as gone.
                    let Some(propstats) = asked.propstats(&path, row, &mut budget, &mut walker).await? else { continue };
                    // A member whose name changed is gone at its old name too. A first sync sends no gone member, so
                    // it counts none (final review A, M9).
                    if !first
                        && let Some(old) = known.get(&id).filter(|old| **old != (name.clone(), false))
                        && !answer.gone(old.0.clone(), gone_href(&old.0))
                    {
                        break 'commits;
                    }
                    answered = true;
                    let href = Href::of(root, &path);
                    let response = if propstats.is_empty() {
                        MsResponse::Status { href, status: 200, error: None }
                    } else {
                        MsResponse::Props { href, propstats }
                    };
                    let mut part = response_xml(&response);
                    match (answer.place(part.len()), response) {
                        (Place::Fits, _) => {}
                        (Place::Cut, _) => break 'commits,
                        (Place::Over, MsResponse::Props { href, propstats }) => {
                            part = response_of(href, short_form(propstats, data_name.clone()));
                        }
                        (Place::Over, _) => {}
                    }
                    answer.member(id.clone(), (name, false), &part);
                    members.insert(id);
                }
            }
        }
        // A row of the commit that is not a member now (hidden, soft-deleted, of another calendar, no text) and each
        // departure is gone at the name that the user got before; with no such name it is left out.
        for (_, id, _) in commit.iter().filter(|(_, id, _)| !first && !members.contains(id)) {
            if let Some((name, _)) = known.get(id) {
                if !answer.gone(name.clone(), gone_href(name)) {
                    break 'commits;
                }
                answered = true;
            }
        }
        answer.commit_end(seq, answered && read.horizon.is_some_and(|horizon| seq >= horizon));
    }
    // A cut answer's token is the number of its last cut point.
    let cut = answer.cut_point.filter(|_| answer.cut).map(|(commit, ..)| commit);
    let truncated = cut.is_some() || read.more;
    let Answer { mut body, gone, keep, .. } = answer;
    for (_, part) in gone_to_send(first, &keep, gone) {
        body.push_str(&part);
    }
    if truncated {
        body.push_str(&cut_part);
    }
    walker.report("REPORT", &crate::locks::lock_path(path));
    let db = state.cx.db().clone();
    let (user_id, now, names_scope) = (user.id.as_str().to_string(), state.clock.now_ms(), scope.clone());
    blocking(move || keep_names(&db, &user_id, &names_scope, keep, now)).await?;
    let kind = ScopeKind::Objects(objects, asked.target().mapping);
    let seq = answer_seq(state, user, kind, scope, parents, &read, cut).await?;
    body.push_str(&token_xml(&token_of(&read, scope, seq)));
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
    use crate::xml::names::NS_CALDAV;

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

    fn events(list: &[(&str, u64)]) -> Vec<Event> {
        list.iter().map(|(id, seq)| ((*id).to_string(), *seq, true)).collect()
    }

    /// Only the events that the user sees count to the cap, and a cut page ends at the commit of its last such event
    /// (Task 4b fix round 1, I1).
    #[test]
    fn a_page_counts_only_the_seen_events() {
        let list = events(&[("h1", 3), ("s1", 4), ("h2", 5), ("h3", 6), ("s2", 7), ("h4", 8)]);
        let seen = [false, true, false, false, true, false];
        // One seen event per page: the hidden commits 5, 6 and 8 never end a page.
        assert_eq!(seen_cut(&list, &seen, 1, None, false), (2, true));
        assert_eq!(seen_cut(&list, &seen, 2, None, false), (6, false));
        // Changes are left after the read: the page ends at its last seen commit.
        assert_eq!(seen_cut(&list, &seen, 2, None, true), (5, true));
        // Past the bound with no seen event, the page ends at its last event.
        assert_eq!(seen_cut(&list[..1], &seen[..1], 1, None, true), (1, true));
        // A commit with seen events over the cap is whole; the events below the floor do not count.
        let list = events(&[("a", 1), ("b", 2), ("c", 2), ("d", 3)]);
        assert_eq!(seen_cut(&list, &[true, true, true, true], 1, None, false), (1, true));
        assert_eq!(seen_cut(&list, &[true, true, true, true], 2, Some(2), false), (3, true));
    }

    /// The bound of the hook refusals ends a page at the start of the commit of the first row that was not checked; with
    /// no commit checked whole, or with the last one below the horizon, there is no page (Task 4b fix round 3).
    #[test]
    fn the_hook_bound_ends_a_page_on_a_checked_commit() {
        let list = events(&[("a", 3), ("b", 4), ("c", 4), ("d", 5)]);
        assert_eq!(bound_cut(&list, 2, None), Some(1), "the commit 4 is not whole: the page ends after the commit 3");
        assert_eq!(bound_cut(&list, 3, None), Some(3));
        assert_eq!(bound_cut(&list, 1, None), Some(1));
        assert_eq!(bound_cut(&list, 0, None), None, "no commit was checked whole");
        assert_eq!(bound_cut(&events(&[("a", 4), ("b", 4)]), 1, None), None, "one commit, not whole");
        assert_eq!(bound_cut(&list, 3, Some(5)), None, "the commit 5 is at the horizon: it must be in the page");
        assert_eq!(bound_cut(&list, 3, Some(4)), Some(3));
        let below = events(&[("a", 3), ("b", 4), ("c", 6)]);
        assert_eq!(bound_cut(&below, 2, Some(5)), Some(2), "each event at or below the horizon is in the page");
    }

    #[test]
    fn a_whole_answer_has_at_most_the_newest_number() {
        assert_eq!(whole_seq(7, 9, 0, 8), 7, "the property, not the last event");
        assert_eq!(whole_seq(9, 7, 0, 7), 7);
        assert_eq!(whole_seq(3, 9, 5, 5), 5, "never below the token of the request");
        assert_eq!(whole_seq(3, 9, 5, 8), 8, "past the bound: the last event, so the next sync gets further");
        assert_eq!(whole_seq(3, 7, 5, 8), 7, "at most the newest number");
    }

    /// The first commit of a page is its events up to the first event of another commit (Task 4b fix round 4).
    #[test]
    fn the_first_commit_of_a_page() {
        assert_eq!(first_commit(&events(&[("a", 4), ("b", 4), ("c", 5)])), 2);
        assert_eq!(first_commit(&events(&[("a", 4)])), 1);
        assert_eq!(first_commit(&[]), 0);
    }

    /// A listing writes only the names that the table does not keep (Task 4b fix round 1, I3).
    #[test]
    fn a_listing_writes_only_new_names() {
        let name = |text: &str| (text.to_string(), false);
        let listed = vec![("a".to_string(), name("a.ics")), ("b".to_string(), name("b.ics")), ("b".to_string(), name("b.ics"))];
        let mut known = BTreeMap::new();
        assert_eq!(new_names(listed.clone(), &known), listed[..2].to_vec());
        known.insert("a".to_string(), name("a.ics"));
        known.insert("b".to_string(), name("old.ics"));
        assert_eq!(new_names(listed.clone(), &known), vec![("b".to_string(), name("b.ics"))]);
        known.insert("b".to_string(), name("b.ics"));
        assert!(new_names(listed, &known).is_empty());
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

    /// Past the byte bound, a calendar sync answer goes back to its last cut point: the members and the gone names of the
    /// cut commit leave the answer, and the number of the cut point is the one of its token. A commit that is no cut point
    /// (below the horizon) is passed over.
    #[test]
    fn a_full_answer_ends_on_a_whole_commit() {
        let known = |name: &str| (name.to_string(), false);
        let mut answer = Answer::new("<ms>".to_string(), 4 + 9);
        assert_eq!(answer.place(3), Place::Fits);
        answer.member("a".to_string(), known("a.ics"), "AAA");
        assert!(answer.gone("x.ics".to_string(), "XXX".to_string()));
        answer.commit_end(4, false);
        answer.commit_end(5, true);
        assert_eq!(answer.place(3), Place::Fits);
        answer.member("b".to_string(), known("b.ics"), "BBB");
        assert!(!answer.cut);
        assert_eq!(answer.place(3), Place::Cut, "the fourth part is past the bound");
        assert!(answer.cut);
        assert_eq!(answer.body, "<ms>AAA");
        assert_eq!(answer.gone, [(known("x.ics"), "XXX".to_string())]);
        assert_eq!(answer.keep, [("a".to_string(), known("a.ics"))]);
        assert_eq!(answer.cut_point.map(|(commit, ..)| commit), Some(5));
    }

    /// With no cut point (the first commit of an answer), a part past the bound goes in its short form and nothing is
    /// cut (ruling T9c-A).
    #[test]
    fn a_first_commit_is_never_cut() {
        let mut answer = Answer::new("<ms>".to_string(), 4 + 2);
        assert_eq!(answer.place(3), Place::Over);
        answer.commit_end(3, false);
        assert_eq!(answer.place(3), Place::Over, "a commit below the horizon is no cut point");
        assert!(!answer.cut);
        assert_eq!(answer.body, "<ms>");
    }

    /// The short form keeps only `getetag` (200) and gives `calendar-data` a 404 propstat when it was asked: each other
    /// property (large values too) and the 404 names leave.
    #[test]
    fn the_short_form_has_a_404_calendar_data() {
        let data = PropName::new(NS_CALDAV, "calendar-data");
        let etag = PropName::dav("getetag");
        let propstats = || {
            vec![
                PropStat {
                    status: 200,
                    props: vec![
                        (PropName::dav("displayname"), PropValue::Text("x".repeat(4096))),
                        (etag.clone(), PropValue::Text("\"e\"".to_string())),
                        (PropName::new("urn:example", "dead"), PropValue::Text("y".repeat(4096))),
                        (data.clone(), PropValue::Text("TEXT".to_string())),
                    ],
                    error: None,
                },
                PropStat { status: 404, props: vec![(PropName::new("urn:example", "unknown"), PropValue::Empty)], error: None },
            ]
        };
        let short = short_form(propstats(), Some(data.clone()));
        assert_eq!(short.len(), 2);
        assert_eq!((short[0].status, short[0].props.len()), (200, 1));
        assert_eq!(short[0].props[0].0, etag);
        assert_eq!((short[1].status, short[1].props.len(), short[1].props[0].0.clone()), (404, 1, data.clone()));
        let no_data = short_form(propstats(), None);
        assert_eq!((no_data.len(), no_data[0].props.len(), no_data[0].props[0].0.clone()), (1, 1, etag.clone()));
    }

    /// No gone member in a first sync; else each gone name once, and none that a changed member has.
    #[test]
    fn gone_names_are_sent_once() {
        let known = |name: &str| (name.to_string(), false);
        let kept = vec![("b".to_string(), known("b.ics"))];
        let gone = vec![(known("a.ics"), 1), (known("b.ics"), 2), (known("a.ics"), 3)];
        assert_eq!(gone_to_send(true, &kept, gone.clone()), []);
        assert_eq!(gone_to_send(false, &kept, gone), [(known("a.ics"), 1)]);
    }
}
