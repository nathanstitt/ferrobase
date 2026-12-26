//! `MKCOL` of a folder (RFC 4918 section 9.3, RFC 5689; spec 13.2, 13.3; plan ruling 15). An empty body makes a folder
//! row; an extended MKCOL whose resource type is only `collection` makes one too, with its other properties as dead
//! properties of the user in the same transaction. A calendar or an address book below `/dav/files/` is 403; each other
//! body is 415. A name that exists is 405; a shown name is 409; a missing parent is 409. A lock on the folder that gets
//! the member, or of depth infinity above it, needs its token in `If` (423, spec 13.4). At a calendar path, an extended
//! MKCOL of a calendar is a MKCALENDAR ([`crate::caldav::mkcalendar::mkcol_calendar`]). At a card home or a book path,
//! only an extended MKCOL of an address book is permitted ([`crate::carddav::mkcol::mkcol_book`]).

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ferrobase_data::{Row, Value};
use serde_json::json;

use crate::dead_props::DeadProps;
use crate::error::{DavError, Precondition};
use crate::files::{allowed, id_of, name_shown, need_privileges, new_row_id, props_key, refusal, user_data, write_refusal};
use crate::hooks::{HookEvent, KIND_FILES, call_hook};
use crate::methods::{Target, lock};
use crate::path::{DavPath, is_valid_name};
use crate::resolve::{Resource, blocking, text_of};
use crate::xml::names::{NS_DAV, PropName};
use crate::xml::read::{PatchOp, RequestBody, read_body};

/// The dead properties of an extended MKCOL: each property of its `set` that is not the resource type.
fn properties_of(state: &crate::state::DavState, bytes: &[u8]) -> Result<Vec<PatchOp>, DavError> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    let unsupported = refusal(415, "dav_mkcol_body");
    let Ok(Some(RequestBody::Mkcol { resource_types, set })) = read_body(bytes, state.settings.xml_limits()) else {
        return Err(unsupported);
    };
    if resource_types.iter().any(|kind| *kind != PropName::dav("collection")) {
        return Err(DavError::Status { status: 403, precondition: Some(Precondition::dav("valid-resourcetype")), code: "dav_mkcol_kind" });
    }
    Ok(set
        .into_iter()
        .filter(|(name, _)| name.ns != NS_DAV || name.local != "resourcetype")
        .map(|(name, value)| PatchOp::Set(name, value))
        .collect())
}

/// The answer of a `MKCOL` at the path of `target` with `body`.
///
/// # Errors
/// As the module says; 403 `need-privileges` for a refusal of a rule; the status of a refusing hook; 500 for a failed
/// hook.
pub async fn mkcol(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { state, user, mapping, path, resource, .. } = *target;
    if matches!(path, DavPath::Calendar { .. }) {
        return crate::caldav::mkcalendar::mkcol_calendar(target, headers, body).await;
    }
    if matches!(path, DavPath::CardHome { .. } | DavPath::Book { .. }) {
        return crate::carddav::mkcol::mkcol_book(target, headers, body).await;
    }
    let DavPath::Files { names, .. } = path else { return Err(DavError::NotImplemented) };
    let Some(name) = names.last().cloned() else { return Err(refusal(405, "dav_exists")) };
    let (entry, parent) = match resource {
        Resource::Missing { parent: Some(parent) } => match parent.as_ref() {
            Resource::FileEntryRoot(entry) => (entry, None),
            Resource::Folder(entry, row) => (entry, Some(id_of(row)?)),
            _ => return Err(refusal(409, "dav_parent_missing")),
        },
        Resource::Missing { parent: None } => return Err(refusal(409, "dav_parent_missing")),
        Resource::Folder(entry, row) | Resource::File(entry, row, _) if text_of(row, &entry.name_field) != Some(name.as_str()) => {
            return Err(name_shown());
        }
        _ => return Err(refusal(405, "dav_exists")),
    };
    // A body over `maxXmlBytes` is 413 (Task 8 fix round 1, M4); the read stops at the limit. A broken connection gets no
    // answer, so its refusal does not matter.
    let bytes = axum::body::to_bytes(body, state.settings.max_xml_bytes).await.map_err(|_| refusal(413, "dav_xml_too_large"))?;
    let props = properties_of(state, &bytes)?;
    if !is_valid_name(&name) {
        return Err(refusal(400, "dav_bad_name"));
    }
    // The lock check (spec 13.4): the new name, and the folder that gets a member.
    let mut writes = vec![lock::written(path, resource)];
    writes.extend(lock::written_parent(path, resource));
    lock::check(target, headers, writes, &[]).await?;
    let id = new_row_id(state)?;
    let parent_value = parent.clone().map_or(Value::Null, Value::Text);
    let mut row = Row::from([
        ("id".to_string(), Value::Text(id.clone())),
        (entry.name_field.clone(), Value::Text(name.clone())),
        (entry.parent.clone(), parent_value),
        (entry.folder.clone(), Value::Bool(true)),
        (entry.owner.clone(), Value::Text(user.id.as_str().to_string())),
    ]);
    let (data, items, checked) = (user_data(state, user)?, entry.items.clone(), row.clone());
    if !blocking(move || allowed(data.can_create(&items, &checked))).await? {
        return Err(need_privileges());
    }
    let input = json!({
        "kind": KIND_FILES,
        "entry": entry.name,
        "user": user.id.as_str(),
        "resource": parent,
        "create": true,
        "index": {},
        "set": { entry.name_field.clone(): name, entry.parent.clone(): parent, entry.folder.clone(): true },
    });
    let answer = call_hook(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user()).await?;
    row.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))));
    let (data, items, key, user_id, now) =
        (user_data(state, user)?, entry.items.clone(), props_key(entry, &id), user.id.as_str().to_string(), state.clock.now_ms());
    let insert = ferrobase_packages::package_data::DataOp::Insert { collection: items, row };
    let written = blocking(move || {
        Ok(data.batch_also(vec![insert], move |tx| match props.is_empty() {
            true => Ok(Ok(Vec::new())),
            false => DeadProps::write_in(tx, &user_id, &key, &props, now),
        }))
    })
    .await?;
    match written {
        Ok(Ok(_)) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::CREATED;
            Ok(response)
        }
        Ok(Err(_)) => Err(DavError::Status { status: 403, precondition: None, code: "dav_mkcol_props" }),
        Err(error) => Err(write_refusal(&error)),
    }
}
