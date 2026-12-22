//! `DELETE` of a calendar object (spec 9.5, 16.1, 16.4; ruling P4). `If-Match` and `If-None-Match` against the ETag of
//! the row (412), the lock check of the row and of its calendar (spec 13.4), the rule of the write as the user (403
//! `need-privileges`; a refused DELETE runs no hook), the `beforeDelete` hook, then one transaction as the user with the
//! row version: the delete of the row, or with `deletedAt` one update of `deletedAt` = now and `href` = null (so the name
//! is free at once), and the delete of the `_dav_props` rows of the row. A stale row is 412 with `If-Match`; else the row
//! is read and checked again one time, with the hook, then 409.
//!
//! A COPY or a MOVE with `Overwrite: T` onto an object removes it with the same checks ([`removal`]), in the transaction
//! of its own write.

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp};
use serde_json::json;

use super::ObjectEntry;
use super::put::{Place, check_conditions, conditions_name_tag};
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::{allowed, id_of, need_privileges, refusal, user_data, version_of, write_refusal};
use crate::hooks::{HookEvent, KIND_CALENDARS, call_hook};
use crate::methods::{Target, lock};
use crate::resolve::{blocking, not_found, resolve};

/// The removal of one object, after its checks: the write of the row and its `_dav_props` key. The caller writes the op
/// and deletes the key in one transaction as the user.
#[derive(Debug, Clone)]
pub(crate) struct ObjectRemoval {
    /// The delete of the row, or the update of `deletedAt` and `href`, with the row version that the read gave.
    pub(crate) op: DataOp,
    /// The `_dav_props` key of the row.
    pub(crate) key: String,
}

/// The removal of the object `row` of `entry` as the user of `target`: the rule of the write (403 `need-privileges`) and
/// then the `beforeDelete` hook (spec 9.5). A refused removal runs no hook.
///
/// # Errors
/// 403 `need-privileges`; the refusal of the hook; 503 and 500 for the checks.
pub(crate) async fn removal(target: &Target<'_>, entry: &ObjectEntry, row: &Row) -> Result<ObjectRemoval, DavError> {
    let Target { state, user, mapping, .. } = *target;
    let (id, collection) = (id_of(row)?, entry.map.collection.clone());
    let op = match &entry.map.deleted_at {
        Some(column) => DataOp::Update {
            collection,
            id: id.clone(),
            set: Row::from([(column.clone(), Value::Int(state.clock.now_ms())), (entry.map.href.clone(), Value::Null)]),
            version: version_of(row),
        },
        None => DataOp::Delete { collection, id: id.clone(), version: version_of(row) },
    };
    let (data, check_op) = (user_data(state, user)?, op.clone());
    let permitted = blocking(move || match &check_op {
        DataOp::Update { collection, id, set, .. } => allowed(data.can_update(collection, id, set)),
        DataOp::Delete { collection, id, .. } => allowed(data.can_delete(collection, id)),
        DataOp::Insert { .. } => Ok(false),
    })
    .await?;
    if !permitted {
        return Err(need_privileges());
    }
    let input = json!({ "kind": KIND_CALENDARS, "entry": entry.name, "user": user.id.as_str(), "resource": id });
    call_hook(state, mapping, &entry.package, HookEvent::BeforeDelete, input, &user.user()).await?;
    Ok(ObjectRemoval { op, key: entry.props_key(&id) })
}

/// The answer of a `DELETE` of the calendar object of `target`: 204.
///
/// # Errors
/// The refusals of [`delete_object`].
pub async fn delete(target: &Target<'_>, headers: &HeaderMap) -> Result<Response, DavError> {
    let place = Place::of(target.path, target.resource)?;
    let entry = ObjectEntry::of_calendar(&place.calendar().entry);
    delete_object(target, &entry, headers).await?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    Ok(response)
}

/// The DELETE of the calendar object at the place of `target` with the request `headers`.
///
/// # Errors
/// 404 for no live object that the user reads; 412 for a failed condition or a stale row with `If-Match`; 423 for a lock;
/// 403 `need-privileges`; the refusal of the hook; 409 after a second stale row; 503 in read-only mode; 503 and 500 for
/// the reads and the writes.
pub async fn delete_object(target: &Target<'_>, entry: &ObjectEntry, headers: &HeaderMap) -> Result<(), DavError> {
    let Target { state, user, mapping, path, .. } = *target;
    let mut resource = target.resource.clone();
    for _ in 0..2 {
        let place = Place::of(path, &resource)?;
        let Some(row) = place.row() else { return Err(not_found()) };
        // The ETag of GET (spec 16.4): of the merged or built text when the web app changed or made the row. It is made
        // only for a condition that compares a tag (fix round 1, I2); `*` asks only whether the row is there.
        let etag = if lock::if_names_tag(headers) || conditions_name_tag(headers) {
            Some(super::get::calendar_text(target, place.calendar(), row).await?.etag)
        } else {
            None
        };
        check_conditions(headers, Some(etag.as_deref().unwrap_or_default()))?;
        let mut writes = vec![lock::written(path, &resource)];
        writes.extend(lock::written_parent(path, &resource));
        let etags: Vec<_> = etag.map(|etag| (crate::locks::lock_path(path), etag)).into_iter().collect();
        let checked = lock::check(target, headers, writes, &etags).await?;
        let removed = checked.into_iter().next().ok_or_else(crate::auth::server_error)?;
        let ObjectRemoval { op, key } = removal(target, entry, row).await?;
        let data = user_data(state, user)?;
        let written =
            blocking(move || Ok(data.batch_also(vec![op], move |tx| DeadProps::delete_resource_in(tx, &key).map(Ok::<(), ()>)))).await?;
        match written {
            Ok(_) => {
                state.locks.moved(&removed, None);
                return Ok(());
            }
            Err(DataError::Stale) if headers.contains_key(header::IF_MATCH) => {
                return Err(DavError::Status { status: 412, precondition: None, code: "precondition_failed" });
            }
            Err(DataError::Stale) => resource = resolve(state, user, mapping, path).await?,
            Err(error) => return Err(write_refusal(&error)),
        }
    }
    Err(refusal(409, "conflict"))
}
