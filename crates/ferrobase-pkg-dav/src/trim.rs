//! The daily trim of the private tables of `dav` (spec 13.5; Task 11 I3).
//!
//! `_dav_props`: a row that the web app deletes (or that the schema deletes below a deleted folder) leaves the dead
//! properties of its resource; a deleted user leaves the properties that the user set. The trim removes both.
//!
//! `_dav_sync_names`: the name that `dav` gave a user for a member of a folder or a calendar is the href of the 404 that a
//! later sync sends for it (`sync.rs`). The trim removes the names of a deleted user, the names of a deleted folder or
//! calendar (no sync of it can come), and the name of a deleted member when no valid token can need it: its departure is at or below the horizon of
//! the scope, or the scope has no horizon (no token is valid). A member that still exists stays, also when the user no
//! longer reads it: only a read as the user could show that, and the name is what gives the user the 404 for it.
//!
//! Each read is a page of at most [`PAGE`] keys, and each commit deletes at most [`PAGE`] rows. The functions block their
//! thread (`PackageDb`, `PackageData`): [`run`] calls them in `spawn_blocking`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::departures::MAX_SCOPE_READ;
use ferrobase_data::expr::MAX_LITERALS;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{Expr, QueryError, Scalar, WriteError};
use ferrobase_packages::package_data::PackageData;
use ferrobase_packages::rust_package::PackageContext;
use rusqlite::types::Value as SqlValue;

use crate::auth::server_error;
use crate::error::DavError;
use crate::mapping::Mapping;
use crate::resolve::{blocking, read_error, text_of};
use crate::state::DavState;

/// The most keys of one read, and the most rows that one commit deletes.
pub const PAGE: usize = 500;

/// The address of the core collection of the users.
const USERS: &str = "users";

/// The keys of the resources of `_dav_props` after `?1`.
const PROPS_RESOURCES: &str = "SELECT DISTINCT resource FROM _dav_props WHERE resource > ?1 ORDER BY resource LIMIT ?2";
/// The users of `_dav_props` after `?1`.
const PROPS_USERS: &str = "SELECT DISTINCT user FROM _dav_props WHERE user > ?1 ORDER BY user LIMIT ?2";
/// At most `?3` rows of the resource `?1` that were written at or before `?2`.
const DELETE_PROPS_OF_RESOURCE: &str = "DELETE FROM _dav_props WHERE (user, resource, name) IN \
     (SELECT user, resource, name FROM _dav_props WHERE resource = ?1 AND updated_at <= ?2 LIMIT ?3)";
/// At most `?3` rows of the user `?1` that were written at or before `?2`.
const DELETE_PROPS_OF_USER: &str = "DELETE FROM _dav_props WHERE (user, resource, name) IN \
     (SELECT user, resource, name FROM _dav_props WHERE user = ?1 AND updated_at <= ?2 LIMIT ?3)";
/// The users of `_dav_sync_names` after `?1`.
const NAMES_USERS: &str = "SELECT DISTINCT user FROM _dav_sync_names WHERE user > ?1 ORDER BY user LIMIT ?2";
/// The scopes (entry, scope id) of `_dav_sync_names` after (`?1`, `?2`).
const NAMES_SCOPES: &str = "SELECT DISTINCT entry, scope FROM _dav_sync_names WHERE entry > ?1 OR (entry = ?1 AND scope > ?2) \
     ORDER BY entry, scope LIMIT ?3";
/// The member ids of the scope (`?1`, `?2`) after `?3`.
const NAMES_IDS: &str = "SELECT DISTINCT id FROM _dav_sync_names WHERE entry = ?1 AND scope = ?2 AND id > ?3 ORDER BY id LIMIT ?4";
/// At most `?2` names of the user `?1`.
const DELETE_NAMES_OF_USER: &str = "DELETE FROM _dav_sync_names WHERE (user, entry, scope, id) IN \
     (SELECT user, entry, scope, id FROM _dav_sync_names WHERE user = ?1 LIMIT ?2)";
/// At most `?3` names of the scope (`?1`, `?2`).
const DELETE_NAMES_OF_SCOPE: &str = "DELETE FROM _dav_sync_names WHERE (user, entry, scope, id) IN \
     (SELECT user, entry, scope, id FROM _dav_sync_names WHERE entry = ?1 AND scope = ?2 LIMIT ?3)";
/// At most `?4` names of the member `?3` of the scope (`?1`, `?2`).
const DELETE_NAMES_OF_MEMBER: &str = "DELETE FROM _dav_sync_names WHERE (user, entry, scope, id) IN \
     (SELECT user, entry, scope, id FROM _dav_sync_names WHERE entry = ?1 AND scope = ?2 AND id = ?3 LIMIT ?4)";

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_string())
}

fn count(value: usize) -> SqlValue {
    SqlValue::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

fn query_error(error: &QueryError) -> DavError {
    if matches!(error, QueryError::Stopped) {
        return DavError::Busy { retry_after: 1 };
    }
    tracing::error!(event = "dav_trim_failed", error = %error, "a read of the trim failed");
    server_error()
}

fn write_error(error: &WriteError) -> DavError {
    match error {
        WriteError::Busy => return DavError::Busy { retry_after: 1 },
        WriteError::ReadOnly => return DavError::ReadOnly,
        _ => {}
    }
    tracing::error!(event = "dav_trim_failed", code = error.code(), "a delete of the trim failed");
    server_error()
}

/// The rows of `statement` with `params` and the page size as the last parameter: `columns` texts for each row.
fn page(db: &PackageDb, statement: &'static str, mut params: Vec<SqlValue>, columns: usize) -> Result<Vec<Vec<String>>, DavError> {
    params.push(count(PAGE));
    db.read(move |conn| {
        let mut prepared = conn.prepare(statement)?;
        let rows = prepared.query_map(rusqlite::params_from_iter(params), |row| (0..columns).map(|index| row.get(index)).collect())?;
        rows.collect::<rusqlite::Result<Vec<Vec<String>>>>()
    })
    .map_err(|error| query_error(&error))
}

/// Runs `statement` for each key of `keys` (its parameters, then the most rows to delete as the last one) until it
/// deletes no more rows of the key. Each commit deletes at most [`PAGE`] rows. Gives the count of the deleted rows.
fn delete_keys(db: &PackageDb, statement: &'static str, keys: Vec<Vec<SqlValue>>) -> Result<usize, DavError> {
    let mut pending = VecDeque::from(keys);
    let mut removed = 0;
    while !pending.is_empty() {
        let (deleted, left) = db
            .write(move |tx| {
                let mut budget = PAGE;
                while let Some(key) = pending.front() {
                    let mut params = key.clone();
                    params.push(count(budget));
                    let deleted = tx
                        .execute(statement, rusqlite::params_from_iter(params))
                        .map_err(|error| WriteError::Storage(error.to_string()))?;
                    budget = budget.saturating_sub(deleted);
                    if budget == 0 {
                        // The key can have more rows: it stays first for the next commit.
                        break;
                    }
                    pending.pop_front();
                }
                Ok((PAGE - budget, pending))
            })
            .map_err(|error| write_error(&error))?;
        removed += deleted;
        pending = left;
    }
    Ok(removed)
}

/// The ids of `ids` that have a row in `collection`, read with full authority. A row of [`USERS`] in the state "deleted"
/// (core spec 6a) is not present: the user is gone for the trim.
fn present(system: &PackageData, collection: &str, ids: &[String]) -> Result<BTreeSet<String>, DavError> {
    let mut found = BTreeSet::new();
    for chunk in ids.chunks(MAX_LITERALS) {
        let ids = Expr::In(Box::new(Expr::Field("id".to_string())), chunk.iter().map(|id| Scalar::Text(id.clone())).collect());
        let filter = if collection == USERS {
            Expr::And(vec![ids, Expr::Eq(Box::new(Expr::Field("deleted".to_string())), Box::new(Expr::Value(Scalar::Bool(false))))])
        } else {
            ids
        };
        // `system()` (spec 8.2): the trim has its own logic, "does a row with this id exist", which needs no rule. It skips
        // the read rules, so it also finds a row that no user reads, and that only keeps more rows. The rows are full
        // rows of the core read; the trim reads their ids only and gives nothing of them to anyone.
        let rows = system.find(collection, Some(&filter), &[], Some(chunk.len())).map_err(|error| read_error(&error))?;
        found.extend(rows.iter().filter_map(|row| text_of(row, "id")).map(str::to_string));
    }
    Ok(found)
}

/// The ids of `ids` with no row in `collection`.
fn gone(system: &PackageData, collection: &str, ids: Vec<String>) -> Result<Vec<String>, DavError> {
    let found = present(system, collection, &ids)?;
    Ok(ids.into_iter().filter(|id| !found.contains(id)).collect())
}

/// The full-authority handle; none is a fault of the binary (no data parts).
fn system_of(cx: &PackageContext) -> Result<PackageData, DavError> {
    cx.system().ok_or_else(|| {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data handle; no trim");
        server_error()
    })
}

/// Each page of the first column of `statement` (after the cursor `?1`), given to `each`.
fn each_page(db: &PackageDb, statement: &'static str, mut each: impl FnMut(Vec<String>) -> Result<(), DavError>) -> Result<(), DavError> {
    let mut after = String::new();
    loop {
        let rows = page(db, statement, vec![text(&after)], 1)?;
        let full = rows.len() >= PAGE;
        let keys: Vec<String> = rows.into_iter().filter_map(|row| row.into_iter().next()).collect();
        let Some(last) = keys.last().cloned() else { return Ok(()) };
        each(keys)?;
        if !full {
            return Ok(());
        }
        after = last;
    }
}

/// The collections whose rows can have a key of the entry name `name`: the items of a file entry, the calendars and objects
/// of a calendar entry, and the books and cards of an address-book entry (S28: entries of different kinds can have one
/// name, so a key is gone only when no collection of that name holds its row). `None` when the trim cannot tell: no
/// valid entry has the name.
fn collections_of(mapping: &Mapping, name: &str) -> Option<Vec<String>> {
    let mut collections: Vec<String> = mapping.file(name).map(|entry| entry.items.clone()).into_iter().collect();
    if let Some(entry) = mapping.calendar(name) {
        collections.extend([entry.parent.collection.clone(), entry.objects.collection.clone()]);
    }
    if let Some(entry) = mapping.book(name) {
        collections.extend([entry.parent.collection.clone(), entry.objects.collection.clone()]);
    }
    (!collections.is_empty()).then_some(collections)
}

/// The resources of `keys` (`<entry>:<row id>`) whose row is gone from each collection of the entry name. A key of an
/// entry name that [`collections_of`] cannot judge stays: the trim cannot tell if its row exists.
fn gone_resources(system: &PackageData, mapping: &Mapping, keys: Vec<String>) -> Result<Vec<String>, DavError> {
    let mut by_entry: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for key in keys {
        // A row id holds no `:`; an entry name can.
        if let Some((entry, id)) = key.rsplit_once(':') {
            by_entry.entry(entry.to_string()).or_default().push(id.to_string());
        }
    }
    let mut resources = Vec::new();
    for (name, mut ids) in by_entry {
        let Some(collections) = collections_of(mapping, &name) else { continue };
        for collection in &collections {
            if ids.is_empty() {
                break;
            }
            ids = gone(system, collection, ids)?;
        }
        resources.extend(ids.into_iter().map(|id| format!("{name}:{id}")));
    }
    Ok(resources)
}

/// Deletes `_dav_props` rows whose row is gone, and the rows of a user who is gone. A row written after `now` stays (it is
/// newer than the trim). Uses `system()` for id reads only (spec 8.2): its own logic is "does the row exist", which needs
/// no rule. Gives the count of the deleted rows.
///
/// # Errors
/// 503 for a stopped read or a busy writer; 500 for a fault of the storage or no data handle.
pub fn trim_props(cx: &PackageContext, mapping: &Mapping, now: i64) -> Result<usize, DavError> {
    let (system, db) = (system_of(cx)?, cx.db());
    let mut removed = 0;
    each_page(db, PROPS_RESOURCES, |keys| {
        let keys = gone_resources(&system, mapping, keys)?.into_iter().map(|key| vec![text(&key), SqlValue::Integer(now)]).collect();
        removed += delete_keys(db, DELETE_PROPS_OF_RESOURCE, keys)?;
        Ok(())
    })?;
    each_page(db, PROPS_USERS, |users| {
        let keys = gone(&system, USERS, users)?.into_iter().map(|user| vec![text(&user), SqlValue::Integer(now)]).collect();
        removed += delete_keys(db, DELETE_PROPS_OF_USER, keys)?;
        Ok(())
    })?;
    Ok(removed)
}

/// The ids of `gone` whose name no valid token of the scope can need: with a horizon, the ids that have no departure
/// above it (a token at or above the horizon was made after each older departure, so it never asks for that 404); with
/// no horizon, each id (no token is valid).
fn unneeded(gone: Vec<String>, departed_above_horizon: Option<&BTreeSet<String>>) -> Vec<String> {
    match departed_above_horizon {
        None => gone,
        Some(departed) => gone.into_iter().filter(|id| !departed.contains(id)).collect(),
    }
}

/// One kind of sync scope of an entry name: the collection of its scope rows (the folders of a file entry, the calendars of
/// a calendar entry), and the collection and the scope column of its members.
struct ScopeKind<'a> {
    name: &'a str,
    /// The collection of the scope rows: the scope id is a row id of it.
    parents: &'a str,
    /// The collection of the members.
    items: &'a str,
    /// The scope column of the members.
    column: &'a str,
}

/// The kinds of sync scope of the entry name `name`: of its file entry, its calendar entry and its address-book entry
/// (S28: each can have one name). Empty when the trim cannot tell: no valid entry has the name.
fn scope_kinds<'a>(mapping: &'a Mapping, name: &'a str) -> Vec<ScopeKind<'a>> {
    let mut kinds = Vec::new();
    if let Some(entry) = mapping.file(name) {
        kinds.push(ScopeKind { name, parents: &entry.items, items: &entry.items, column: &entry.parent });
    }
    if let Some(entry) = mapping.calendar(name) {
        kinds.push(ScopeKind { name, parents: &entry.parent.collection, items: &entry.objects.collection, column: &entry.objects.parent });
    }
    if let Some(entry) = mapping.book(name) {
        kinds.push(ScopeKind { name, parents: &entry.parent.collection, items: &entry.objects.collection, column: &entry.objects.parent });
    }
    kinds
}

/// The ids that left `scope` of `kind` above its horizon; `None` when the pair has no horizon. In pages of
/// `MAX_SCOPE_READ` (a page never splits one commit, so the next page starts after the number of its last departure).
fn departed_above_horizon(cx: &PackageContext, kind: &ScopeKind<'_>, scope: &str) -> Result<Option<BTreeSet<String>>, DavError> {
    let changes = cx.changes().ok_or_else(|| {
        tracing::error!(event = "dav_no_data", "the binary gave the package no change handle; no trim of the sync names");
        server_error()
    })?;
    let Some(horizon) = changes.horizon(kind.items, kind.column).map_err(|error| read_error(&error))? else { return Ok(None) };
    let mut ids = BTreeSet::new();
    let mut after = horizon;
    loop {
        let departures = changes.departed(kind.items, kind.column, scope, after, MAX_SCOPE_READ).map_err(|error| read_error(&error))?;
        let full = departures.len() >= MAX_SCOPE_READ;
        let Some(last) = departures.last().map(|(_, seq)| *seq) else { return Ok(Some(ids)) };
        ids.extend(departures.into_iter().map(|(id, _)| id.as_str().to_string()));
        if !full {
            return Ok(Some(ids));
        }
        after = last;
    }
}

/// The names of the live scope `scope` of `kind` that no sync can need: of a gone member whose departure no valid token
/// needs ([`unneeded`]). Deletes them; gives their count.
fn trim_scope(cx: &PackageContext, system: &PackageData, kind: &ScopeKind<'_>, scope: &str) -> Result<usize, DavError> {
    let db = cx.db();
    let mut departed: Option<Option<BTreeSet<String>>> = None;
    let mut removed = 0;
    let mut after = String::new();
    loop {
        let rows = page(db, NAMES_IDS, vec![text(kind.name), text(scope), text(&after)], 1)?;
        let full = rows.len() >= PAGE;
        let ids: Vec<String> = rows.into_iter().filter_map(|row| row.into_iter().next()).collect();
        let Some(last) = ids.last().cloned() else { return Ok(removed) };
        let gone_ids = gone(system, kind.items, ids)?;
        if !gone_ids.is_empty() {
            if departed.is_none() {
                departed = Some(departed_above_horizon(cx, kind, scope)?);
            }
            let unneeded = unneeded(gone_ids, departed.as_ref().and_then(Option::as_ref));
            let keys = unneeded.iter().map(|id| vec![text(kind.name), text(scope), text(id)]).collect();
            removed += delete_keys(db, DELETE_NAMES_OF_MEMBER, keys)?;
        }
        if !full {
            return Ok(removed);
        }
        after = last;
    }
}

/// Deletes the `_dav_sync_names` rows that no sync can need: the names of a gone user, of a gone folder or calendar (the
/// scope row is in no collection of the entry name, [`scope_kinds`]), and of a gone member whose departure no valid token
/// needs. Uses `system()` for id reads only (spec 8.2). Gives the count of the
/// deleted rows.
///
/// # Errors
/// 503 for a stopped read or a busy writer; 500 for a fault of the storage or no data handle.
pub fn trim_sync_names(cx: &PackageContext, mapping: &Mapping) -> Result<usize, DavError> {
    let (system, db) = (system_of(cx)?, cx.db());
    let mut removed = 0;
    each_page(db, NAMES_USERS, |users| {
        let keys = gone(&system, USERS, users)?.into_iter().map(|user| vec![text(&user)]).collect();
        removed += delete_keys(db, DELETE_NAMES_OF_USER, keys)?;
        Ok(())
    })?;
    let mut after = (String::new(), String::new());
    loop {
        let rows = page(db, NAMES_SCOPES, vec![text(&after.0), text(&after.1)], 2)?;
        let full = rows.len() >= PAGE;
        let scopes: Vec<(String, String)> = rows.into_iter().filter_map(|row| Some((row.first()?.clone(), row.get(1)?.clone()))).collect();
        let Some(last) = scopes.last().cloned() else { return Ok(removed) };
        let mut by_entry: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (entry, scope) in scopes {
            by_entry.entry(entry).or_default().push(scope);
        }
        for (name, scopes) in by_entry {
            // The names of an entry that the mapping does not have now stay: the trim cannot tell if their rows exist.
            let kinds = scope_kinds(mapping, &name);
            if kinds.is_empty() {
                continue;
            }
            // A scope is gone when no kind of the name holds its row (S28); a live scope is of the first kind that does.
            let mut left = scopes;
            let mut live: Vec<(&ScopeKind<'_>, String)> = Vec::new();
            for kind in &kinds {
                let gone_here: BTreeSet<String> = gone(&system, kind.parents, left.clone())?.into_iter().collect();
                let (gone_scopes, found): (Vec<String>, Vec<String>) = left.into_iter().partition(|scope| gone_here.contains(scope));
                live.extend(found.into_iter().map(|scope| (kind, scope)));
                left = gone_scopes;
            }
            let keys = left.iter().map(|scope| vec![text(&name), text(scope)]).collect();
            removed += delete_keys(db, DELETE_NAMES_OF_SCOPE, keys)?;
            for (kind, scope) in &live {
                removed += trim_scope(cx, &system, kind, scope)?;
            }
        }
        if !full {
            return Ok(removed);
        }
        after = last;
    }
}

/// The counts of the rows that one trim removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trimmed {
    /// The rows of `_dav_props`.
    pub props: usize,
    /// The rows of `_dav_sync_names`.
    pub names: usize,
}

/// One trim of both tables, with the mapping of the current generation and the clock of `state`.
///
/// # Errors
/// 503 when no pool runs, for a stopped read or a busy writer; 500 for a fault of the storage.
pub async fn run(state: &Arc<DavState>) -> Result<Trimmed, DavError> {
    let mapping = state.mapping.current(state).await?;
    let (cx, now) = (state.cx.clone(), state.clock.now_ms());
    blocking(move || Ok(Trimmed { props: trim_props(&cx, &mapping, now)?, names: trim_sync_names(&cx, &mapping)? })).await
}

/// The time from the start of the package to its first trim. A trim at any time is safe beside requests; the delay keeps
/// the binary tests deterministic: no scheduled trim runs while a test runs, so only the test route (`POST
/// /dav/_test/trim`) removes rows, and its counts are exact. The cost: a server that runs for less than this time does no
/// trim, and the rows stay (with no wrong answer) until a start that runs longer.
const FIRST: Duration = Duration::from_secs(60 * 60);

/// The time between two trims.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// The trim one time a day, the first one [`FIRST`] after the start. The stop of the package ends it (its task is one of
/// [`crate::tree::Walks`]). A trim that fails is logged; the next one comes a day later.
pub async fn daily(state: Arc<DavState>) {
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + FIRST, EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        match run(&state).await {
            Ok(trimmed) => tracing::info!(event = "dav_trim", props = trimmed.props, names = trimmed.names, "the daily trim ended"),
            Err(error) => tracing::error!(event = "dav_trim_failed", error = %error, "the daily trim failed; it runs again in a day"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    /// A gone member whose departure is above the horizon keeps its name (a valid token needs its 404); one at or below
    /// it, and each one of a scope with no horizon, loses it.
    #[test]
    fn a_name_goes_only_when_no_token_needs_it() {
        let departed: BTreeSet<String> = ids(&["b"]).into_iter().collect();
        assert_eq!(unneeded(ids(&["a", "b", "c"]), Some(&departed)), ids(&["a", "c"]));
        assert_eq!(unneeded(ids(&["a", "b"]), None), ids(&["a", "b"]));
        assert_eq!(unneeded(ids(&["b"]), Some(&departed)), Vec::<String>::new());
    }
}
