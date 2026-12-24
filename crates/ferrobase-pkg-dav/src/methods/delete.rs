//! `DELETE` of a file or a folder row (spec 9.5, 13.2; plan ruling 13; the coordinator rulings of Task 8). The lock check
//! of the row, of each resource below it and of its folder (spec 13.4; a DELETE drops the locks at the row and below
//! it), the rule of the write as the user (403 `need-privileges`), the `beforeDelete` hook, then one transaction as the
//! user with the row version: the write of the row and the delete of its `_dav_props` rows, and, for a folder, the record
//! of the durable walk below it ([`crate::tree`]). A DELETE never refuses a large folder.
//!
//! - With `deletedAt`: the row gets the mark (the time now); the walk gives it to the rows below.
//! - With no `deletedAt`: the row is deleted. With `onDelete: 'cascade'` on `parent` the schema deletes the rows below in
//!   the same transaction; with no cascade the walk deletes them, deepest first, and then the folder.
//!
//! A stale row is read and checked again one time, with the hook, then 409 (the rule of a PUT with no `If-Match`).
//!
//! A COPY or a MOVE with `Overwrite: T` onto a row that exists removes that row with the same checks and the same writes
//! ([`removal`]), in the transaction of its own write (RFC 4918 sections 9.8.4 and 9.9.3).

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ferrobase_data::{PackageName, Row, Value, WriteError};
use ferrobase_packages::package_data::{DataError, DataOp};
use serde_json::json;

use crate::caldav::home::CalendarRef;
use crate::carddav::home::BookRef;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::{allowed, id_of, need_privileges, new_row_id, props_key, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, KIND_ADDRESSBOOKS, KIND_CALENDARS, KIND_FILES, call_hook};
use crate::mapping::FileEntry;
use crate::methods::{Target, lock};
use crate::resolve::{Resource, blocking, read_error};
use crate::tree::{self, WalkRow};

/// What a DELETE of one row writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The mark of a soft delete.
    Mark(i64),
    /// A delete of the row (a file, or a folder whose rows below go by the cascade).
    Delete,
    /// A walk deletes the rows below and then the folder: no write of the row now.
    Walk,
}

/// The removal of one row, after its checks: the ops of the row, the walk below a folder, and the `_dav_props` rows to
/// delete. The caller writes the ops and [`Removal::also_in`] in one transaction as the user.
#[derive(Debug, Clone)]
pub(crate) struct Removal {
    /// The write of the row: the mark or the delete. Empty for a hard delete with no cascade, where the walk deletes the
    /// rows below and then the folder ([`Removal::walks_first`]).
    pub(crate) ops: Vec<DataOp>,
    /// The walk below a removed folder.
    pub(crate) walk: Option<WalkRow>,
    /// The `_dav_props` key of the row.
    pub(crate) key: String,
    /// The time of the record of the walk.
    pub(crate) now: i64,
}

impl Removal {
    /// True when the walk must delete the tree before another row can take its name: a hard delete with no cascade.
    pub(crate) fn walks_first(&self) -> bool {
        self.ops.is_empty()
    }

    /// The statements of the removal in the open transaction `tx` of the write: the delete of the dead properties of the
    /// row and the record of the walk below it.
    ///
    /// # Errors
    /// A storage error of a statement.
    pub(crate) fn also_in(&self, tx: &rusqlite::Transaction<'_>) -> Result<(), WriteError> {
        if !self.walks_first() {
            DeadProps::delete_resource_in(tx, &self.key)?;
        }
        if let Some(walk) = &self.walk {
            tree::record(tx, walk, self.now)?;
        }
        Ok(())
    }
}

/// The answer of a `DELETE` of the resource of `target`.
///
/// # Errors
/// 403 for a resource that is no row or a refusal of a rule; the status of a refusing hook; 500 for a failed hook; 409
/// for a second stale row; 503 and 500 for the reads and the writes.
pub async fn delete(target: &Target<'_>, headers: &HeaderMap) -> Result<Response, DavError> {
    if let Resource::Calendar(calendar) = target.resource {
        return delete_calendar(target, headers, calendar).await;
    }
    if let Resource::Book(book) = target.resource {
        return delete_book(target, headers, book).await;
    }
    if let Resource::CalObject(..) | Resource::Card(..) = target.resource {
        return crate::object::delete::delete(target, headers).await;
    }
    let (entry, row, folder) = match target.resource {
        Resource::File(entry, row, _) => (entry, row.clone(), false),
        Resource::Folder(entry, row) => (entry, row.clone(), true),
        _ => return Err(DavError::Status { status: 403, precondition: None, code: "dav_not_deletable" }),
    };
    // The lock check (spec 13.4): the row and each resource below a folder, and the folder that loses a member.
    let removed = lock::written(target.path, target.resource);
    let mut writes = vec![if folder { removed.deep() } else { removed }];
    writes.extend(lock::written_parent(target.path, target.resource));
    let etags: Vec<_> = lock::etag_pair(target, headers, target.path, target.resource).await?.into_iter().collect();
    let checked = lock::check(target, headers, writes, &etags).await?;
    // The first target is the row; its rows below hold the locks of other users that the DELETE drops too.
    let removed = checked.into_iter().next().ok_or_else(crate::auth::server_error)?;
    let kind = kind_of(target, entry, folder);
    let mut row = row;
    for attempt in 0..2 {
        if attempt > 0 {
            let Some(again) = reread(target, entry, &row).await? else { return Err(refusal(409, "conflict")) };
            row = again;
        }
        check_rule(target, entry, &row, kind).await?;
        hook(target, entry, &row).await?;
        let removal = plan(target, entry, &row, folder, kind)?;
        if !write(target, &removal).await? {
            continue;
        }
        if let Some(walk) = removal.walk {
            tree::spawn(target.state, entry.clone(), walk);
        }
        target.state.locks.moved(&removed, None);
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NO_CONTENT;
        return Ok(response);
    }
    Err(refusal(409, "conflict"))
}

/// The `DELETE` of a calendar (spec 13.2; S26): the lock check of its row, the rule of the write as the user (the mark of
/// `deletedAt`, else the delete; 403 `need-privileges`), the `beforeDelete` hook, then one transaction as the user with the
/// row version: the write of the parent row and the delete of its `_dav_props` rows (each user's properties and private
/// segments). The objects of a deleted row go by the cascade of the schema; the trim removes their properties. A stale
/// row is resolved again one time, and the conditions, the locks, the rule and the hook run again (final review B,
/// minor 4); a calendar that is gone then is 409.
async fn delete_calendar(target: &Target<'_>, headers: &HeaderMap, calendar: &CalendarRef) -> Result<Response, DavError> {
    let entry = &calendar.entry;
    let parent = Parent {
        kind: KIND_CALENDARS,
        entry: &entry.name,
        package: &entry.package,
        collection: &entry.parent.collection,
        deleted_at: entry.parent.deleted_at.as_ref(),
        id: &calendar.parent_id,
        key: calendar.props_key(),
    };
    let id = calendar.parent_id.clone();
    delete_parent(target, headers, &parent, move |resource| match resource {
        Resource::Calendar(again) if again.parent_id == id => Some(again.row.clone()),
        _ => None,
    })
    .await
}

/// The `DELETE` of an address book (spec 13.2), as the DELETE of a calendar: the lock check of the book and of each card
/// in it, the rule of the write as the user (the mark of `deletedAt`, else the delete; 403 `need-privileges`), the
/// `beforeDelete` hook of kind `addressbooks`, then one transaction as the user with the row version: the write of the
/// parent row and the delete of its `_dav_props` rows. The cards of a deleted row go by the cascade of the schema.
async fn delete_book(target: &Target<'_>, headers: &HeaderMap, book: &BookRef) -> Result<Response, DavError> {
    let entry = &book.entry;
    let parent = Parent {
        kind: KIND_ADDRESSBOOKS,
        entry: &entry.name,
        package: &entry.package,
        collection: &entry.parent.collection,
        deleted_at: entry.parent.deleted_at.as_ref(),
        id: &book.parent_id,
        key: book.props_key(),
    };
    let id = book.parent_id.clone();
    delete_parent(target, headers, &parent, move |resource| match resource {
        Resource::Book(again) if again.parent_id == id => Some(again.row.clone()),
        _ => None,
    })
    .await
}

/// The parent row of a calendar or an address book that a DELETE removes.
struct Parent<'a> {
    /// The `kind` of the hook input.
    kind: &'static str,
    /// The name of the entry.
    entry: &'a str,
    /// The package of the entry: its hook runs.
    package: &'a PackageName,
    /// The parent collection.
    collection: &'a str,
    /// The date column of a soft delete.
    deleted_at: Option<&'a String>,
    /// The id of the row.
    id: &'a str,
    /// The `_dav_props` key of the row.
    key: String,
}

/// The DELETE of the parent row `parent` (a calendar or an address book). `row_of` gives the row of a resource that is
/// still the same parent; `None` (another resource, or gone) is 409 after a stale row.
async fn delete_parent(
    target: &Target<'_>,
    headers: &HeaderMap,
    parent: &Parent<'_>,
    row_of: impl Fn(&Resource) -> Option<Row>,
) -> Result<Response, DavError> {
    let Target { state, user, mapping, .. } = *target;
    let (collection, id, key) = (parent.collection.to_string(), parent.id.to_string(), parent.key.clone());
    let mut resource = target.resource.clone();
    for attempt in 0..2 {
        if attempt > 0 {
            resource = crate::resolve::resolve(state, user, mapping, target.path).await?;
        }
        let Some(row) = row_of(&resource) else { return Err(refusal(409, "conflict")) };
        let etags: Vec<_> = lock::etag_pair(target, headers, target.path, &resource).await?.into_iter().collect();
        // The parent and each object in it (fix round 2): a lock of an object blocks the DELETE of its parent.
        let checked = lock::check(target, headers, vec![lock::written(target.path, &resource).deep()], &etags).await?;
        let removed = checked.into_iter().next().ok_or_else(crate::auth::server_error)?;
        let data = user_data(state, user)?;
        let op = match parent.deleted_at {
            Some(column) => DataOp::Update {
                collection: collection.clone(),
                id: id.clone(),
                set: Row::from([(column.clone(), Value::Int(state.clock.now_ms()))]),
                version: version_of(&row),
            },
            None => DataOp::Delete { collection: collection.clone(), id: id.clone(), version: version_of(&row) },
        };
        let (check, check_op) = (data.clone(), op.clone());
        let permitted = blocking(move || match &check_op {
            DataOp::Update { collection, id, set, .. } => allowed(check.can_update(collection, id, set)),
            DataOp::Delete { collection, id, .. } => allowed(check.can_delete(collection, id)),
            DataOp::Insert { .. } => Ok(false),
        })
        .await?;
        if !permitted {
            return Err(need_privileges());
        }
        let input = json!({ "kind": parent.kind, "entry": parent.entry, "user": user.id.as_str(), "resource": id });
        call_hook(state, mapping, parent.package, HookEvent::BeforeDelete, input, &user.user()).await?;
        let also_key = key.clone();
        let written =
            blocking(move || Ok(data.batch_also(vec![op], move |tx| DeadProps::delete_resource_in(tx, &also_key).map(Ok::<(), ()>))))
                .await?;
        match written {
            Ok(_) => {
                state.locks.moved(&removed, None);
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::NO_CONTENT;
                return Ok(response);
            }
            Err(DataError::Stale) => {}
            Err(error) => return Err(write_refusal(&error)),
        }
    }
    Err(refusal(409, "conflict"))
}

/// The removal of the row `row` (a folder when `folder`) that a COPY or a MOVE with `Overwrite: T` replaces: the rule of
/// the write as the user and the `beforeDelete` hook, as a DELETE has them.
///
/// # Errors
/// 403 `need-privileges` for a refusal of a rule; the status of a refusing hook; 500 for a failed hook; 503 and 500 for
/// the reads.
pub(crate) async fn removal(target: &Target<'_>, entry: &FileEntry, row: &Row, folder: bool) -> Result<Removal, DavError> {
    let kind = kind_of(target, entry, folder);
    check_rule(target, entry, row, kind).await?;
    hook(target, entry, row).await?;
    plan(target, entry, row, folder, kind)
}

/// What a DELETE of a row of `entry` writes.
fn kind_of(target: &Target<'_>, entry: &FileEntry, folder: bool) -> Kind {
    match (&entry.deleted_at, folder && !entry.parent_cascades) {
        (Some(_), _) => Kind::Mark(target.state.clock.now_ms()),
        (None, false) => Kind::Delete,
        (None, true) => Kind::Walk,
    }
}

/// 403 `need-privileges` when a rule refuses the write as the user: the update of the mark, or the delete.
async fn check_rule(target: &Target<'_>, entry: &FileEntry, row: &Row, kind: Kind) -> Result<(), DavError> {
    let data = user_data(target.state, target.user)?;
    let (items, id) = (entry.items.clone(), id_of(row)?);
    let checked = match (kind, &entry.deleted_at) {
        (Kind::Mark(mark), Some(column)) => {
            let set = Row::from([(column.clone(), Value::Int(mark))]);
            blocking(move || allowed(data.can_update(&items, &id, &set))).await?
        }
        _ => blocking(move || allowed(data.can_delete(&items, &id))).await?,
    };
    if checked { Ok(()) } else { Err(need_privileges()) }
}

/// The `beforeDelete` hook of the entry's package (spec 9.5).
async fn hook(target: &Target<'_>, entry: &FileEntry, row: &Row) -> Result<(), DavError> {
    let Target { state, user, mapping, .. } = *target;
    let input = json!({ "kind": KIND_FILES, "entry": entry.name, "user": user.id.as_str(), "resource": id_of(row)? });
    call_hook(state, mapping, &entry.package, HookEvent::BeforeDelete, input, &user.user()).await.map(drop)
}

/// The ops and the walk of the removal of `row` with the row version that the read gave.
fn plan(target: &Target<'_>, entry: &FileEntry, row: &Row, folder: bool, kind: Kind) -> Result<Removal, DavError> {
    let Target { state, user, .. } = *target;
    let (id, version) = (id_of(row)?, version_of(row));
    let walk_of = |mark| -> Result<WalkRow, DavError> {
        Ok(WalkRow {
            id: new_row_id(state)?,
            user: user.id.as_str().to_string(),
            entry: entry.name.clone(),
            root: id.clone(),
            mark,
            staged: None,
        })
    };
    let walk = match (folder, kind) {
        (true, Kind::Mark(mark)) => Some(walk_of(Some(mark))?),
        (true, Kind::Walk) => Some(walk_of(None)?),
        _ => None,
    };
    let ops = match (kind, &entry.deleted_at) {
        (Kind::Mark(mark), Some(column)) => {
            vec![DataOp::Update {
                collection: entry.items.clone(),
                id: id.clone(),
                set: Row::from([(column.clone(), Value::Int(mark))]),
                version,
            }]
        }
        (Kind::Walk, _) => Vec::new(),
        _ => vec![DataOp::Delete { collection: entry.items.clone(), id: id.clone(), version }],
    };
    Ok(Removal { ops, walk, key: props_key(entry, &id), now: state.clock.now_ms() })
}

/// Records the walk of a hard delete with no cascade (a write of the private tables only): the walk writes each row, the
/// folder last.
///
/// # Errors
/// 500 when the record fails.
pub(crate) async fn record_walk(target: &Target<'_>, removal: &Removal) -> Result<(), DavError> {
    let (db, removal) = (target.state.cx.db().clone(), removal.clone());
    blocking(move || {
        db.write(move |tx| removal.also_in(tx)).map_err(|_| {
            tracing::error!(event = "dav_walk_failed", "the walk below a deleted folder cannot be recorded");
            crate::auth::server_error()
        })
    })
    .await
}

/// The write of the DELETE in one transaction as the user. `true` when it is done; `false` for a stale row.
async fn write(target: &Target<'_>, removal: &Removal) -> Result<bool, DavError> {
    if removal.walks_first() {
        record_walk(target, removal).await?;
        return Ok(true);
    }
    let data = user_data(target.state, target.user)?;
    let (ops, also) = (removal.ops.clone(), removal.clone());
    let written = blocking(move || Ok(data.batch_also(ops, move |tx| also.also_in(tx).map(Ok::<(), ()>)))).await?;
    match written {
        Ok(_) => Ok(true),
        Err(DataError::Stale) => Ok(false),
        Err(error) => Err(write_refusal(&error)),
    }
}

/// The row of `row` read again as the user; `None` for a row that is gone, hidden or soft-deleted.
async fn reread(target: &Target<'_>, entry: &FileEntry, row: &Row) -> Result<Option<Row>, DavError> {
    let data = user_data(target.state, target.user)?;
    let (items, id, deleted_at) = (entry.items.clone(), id_of(row)?, entry.deleted_at.clone());
    blocking(move || {
        let row = data.get(&items, &id).map_err(|error| read_error(&error))?;
        let live = |row: &Row| deleted_at.as_ref().is_none_or(|column| matches!(row.get(column), None | Some(Value::Null)));
        Ok(row.filter(live))
    })
    .await
}
