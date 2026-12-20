//! `DELETE` of a file or a folder row (spec 9.5, 13.2; plan ruling 13; the coordinator rulings of Task 8). The rule of
//! the write as the user (403 `need-privileges`), the `beforeDelete` hook, then one transaction as the user with the row
//! version: the write of the row and the delete of its `_dav_props` rows, and, for a folder, the record of the durable
//! walk below it ([`crate::tree`]). A DELETE never refuses a large folder.
//!
//! - With `deletedAt`: the row gets the mark (the time now); the walk gives it to the rows below.
//! - With no `deletedAt`: the row is deleted. With `onDelete: 'cascade'` on `parent` the schema deletes the rows below in
//!   the same transaction; with no cascade the walk deletes them, deepest first, and then the folder.
//!
//! A stale row is read and checked again one time, with the hook, then 409 (the rule of a PUT with no `If-Match`).

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp};
use serde_json::json;

use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::{allowed, id_of, need_privileges, new_row_id, props_key, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, call_hook};
use crate::mapping::FileEntry;
use crate::methods::Target;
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

/// The answer of a `DELETE` of the resource of `target`.
///
/// # Errors
/// 403 for a resource that is no row or a refusal of a rule; the status of a refusing hook; 500 for a failed hook; 409
/// for a second stale row; 503 and 500 for the reads and the writes.
pub async fn delete(target: &Target<'_>) -> Result<Response, DavError> {
    let (entry, row, folder) = match target.resource {
        Resource::File(entry, row, _) => (entry, row.clone(), false),
        Resource::Folder(entry, row) => (entry, row.clone(), true),
        _ => return Err(DavError::Status { status: 403, precondition: None, code: "dav_not_deletable" }),
    };
    let kind = match (&entry.deleted_at, folder && !entry.parent_cascades) {
        (Some(_), _) => Kind::Mark(target.state.clock.now_ms()),
        (None, false) => Kind::Delete,
        (None, true) => Kind::Walk,
    };
    let mut row = row;
    for attempt in 0..2 {
        if attempt > 0 {
            let Some(again) = reread(target, entry, &row).await? else { return Err(refusal(409, "conflict")) };
            row = again;
        }
        check_rule(target, entry, &row, kind).await?;
        hook(target, entry, &row).await?;
        let Some(walk) = write(target, entry, &row, folder, kind).await? else { continue };
        if let Some(walk) = walk {
            tree::spawn(target.state.cx.clone(), entry.clone(), walk);
        }
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NO_CONTENT;
        return Ok(response);
    }
    Err(refusal(409, "conflict"))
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
    let input = json!({ "kind": "files", "entry": entry.name, "user": user.id.as_str(), "resource": id_of(row)? });
    call_hook(state, mapping, &entry.package, HookEvent::BeforeDelete, input, &user.user()).await.map(drop)
}

/// The write of the DELETE in one transaction as the user. `Some(walk)` when it is done (with the walk to run, for a
/// folder); `None` for a stale row.
async fn write(target: &Target<'_>, entry: &FileEntry, row: &Row, folder: bool, kind: Kind) -> Result<Option<Option<WalkRow>>, DavError> {
    let Target { state, user, .. } = *target;
    let (id, version) = (id_of(row)?, version_of(row));
    let walk = match (folder, kind) {
        (true, Kind::Mark(mark)) => Some(WalkRow {
            id: new_row_id(state)?,
            user: user.id.as_str().to_string(),
            entry: entry.name.clone(),
            root: id.clone(),
            mark: Some(mark),
        }),
        (true, Kind::Walk) => Some(WalkRow {
            id: new_row_id(state)?,
            user: user.id.as_str().to_string(),
            entry: entry.name.clone(),
            root: id.clone(),
            mark: None,
        }),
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
    let now = state.clock.now_ms();
    let key = props_key(entry, &id);
    if ops.is_empty() {
        // A hard delete with no cascade: the walk writes each row, the folder last. The record is a write of the private
        // tables only.
        let (db, recorded) = (state.cx.db().clone(), walk.clone());
        blocking(move || {
            db.write(move |tx| match &recorded {
                Some(walk) => tree::record(tx, walk, now),
                None => Ok(()),
            })
            .map_err(|_| {
                tracing::error!(event = "dav_walk_failed", "the walk below a deleted folder cannot be recorded");
                crate::auth::server_error()
            })
        })
        .await?;
        return Ok(Some(walk));
    }
    let data = user_data(state, user)?;
    let recorded = walk.clone();
    let written = blocking(move || {
        Ok(data.batch_also(ops, move |tx| {
            DeadProps::delete_resource_in(tx, &key)?;
            if let Some(walk) = &recorded {
                tree::record(tx, walk, now)?;
            }
            Ok(Ok::<(), ()>(()))
        }))
    })
    .await?;
    match written {
        Ok(_) => Ok(Some(walk)),
        Err(DataError::Stale) => Ok(None),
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
