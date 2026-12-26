//! `PROPPATCH` (spec 13.2, 13.5): `displayname` of a folder or a file renames its row in the same folder (the name check,
//! the `beforeWrite` hook, the rules and the row version); each other property that is not live is a dead property of the
//! signed-in user. All the ops of one request apply or none (RFC 4918 section 9.2): a refusal of one gives 424 to the
//! others. A lock that covers the resource needs its token in `If` (423, spec 13.4).
//!
//! A dead property is private to the user who set it (spec ruling 13): it changes no shared data, so it needs only the
//! read of the resource, which the resolve as the user already proved. A rename changes the row, so it needs the update
//! rule.

use axum::body::Body;
use axum::http::HeaderMap;
use axum::response::Response;
use ferrobase_data::{Row, Value};
use ferrobase_packages::package_data::{DataError, DataOp};
use serde_json::json;

use crate::auth::server_error;
use crate::dead_props::{DeadProps, Statuses};
use crate::error::{DavError, Precondition};
use crate::hooks::{HookEvent, KIND_FILES, call_hook};
use crate::mapping::FileEntry;
use crate::methods::{Target, lock, xml_body};
use crate::path::{DavPath, Href, is_valid_name};
use crate::props::{is_live_name, resource_key};
use crate::resolve::{Resource, blocking, read_error, row_named, text_of};
use crate::xml::names::PropName;
use crate::xml::read::{PatchOp, RequestBody};
use crate::xml::write::{MsResponse, Multistatus, PropStat, PropValue};

/// The status of one op and the precondition element of its propstat.
pub(crate) type Outcome = (u16, Option<Precondition>);

/// The status of an op that is good, in a request where another op failed.
const FAILED_DEPENDENCY: u16 = 424;

/// The outcome of an op on a live property that a client cannot change.
pub(crate) fn protected() -> Outcome {
    (403, Some(Precondition::dav("cannot-modify-protected-property")))
}

/// The outcome of an op that a rule refuses.
pub(crate) fn need_privileges() -> Outcome {
    (403, Some(Precondition::dav("need-privileges")))
}

/// The precondition of a status of [`DeadProps`].
pub(crate) fn dead_outcome(status: u16) -> Outcome {
    match status {
        403 => protected(),
        507 => (507, Some(Precondition::dav("insufficient-storage"))),
        status => (status, None),
    }
}

/// The name of the property of `op`.
pub(crate) fn name_of(op: &PatchOp) -> &PropName {
    match op {
        PatchOp::Set(name, _) | PatchOp::Remove(name) => name,
    }
}

/// The text of a `displayname` value: its inner XML with the entities resolved; `None` when it holds an element.
pub(crate) fn display_text(xml: &str) -> Option<String> {
    if xml.contains('<') {
        return None;
    }
    quick_xml::escape::unescape(xml).ok().map(|text| text.trim().to_string())
}

/// The planned rename of a row.
struct Rename<'a> {
    /// The index of the op.
    index: usize,
    entry: &'a FileEntry,
    row: &'a Row,
    name: String,
}

/// The answer of a `PROPPATCH` of the resource of `target`.
///
/// # Errors
/// 400 for a bad body; a hook that failed (500); the refusals of the reads and of the writes.
pub async fn proppatch(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    let Target { state, user, root, path, resource, .. } = *target;
    let Some(RequestBody::Proppatch(ops)) = xml_body(state, body).await? else {
        return Err(DavError::Status { status: 400, precondition: None, code: "dav_xml_invalid" });
    };
    if let Resource::Calendar(calendar) = resource {
        return crate::caldav::props::proppatch_calendar(target, headers, ops, calendar).await;
    }
    if let Resource::Book(book) = resource {
        return crate::carddav::props::proppatch_book(target, headers, ops, book).await;
    }
    let key = resource_key(resource);
    let row_of = match resource {
        Resource::Folder(entry, row) | Resource::File(entry, row, _) => Some((entry, row)),
        _ => None,
    };
    let display = PropName::dav("displayname");
    let mut outcomes: Vec<Option<Outcome>> = vec![None; ops.len()];
    let (mut dead_ops, mut dead_index) = (Vec::new(), Vec::new());
    let mut rename = None;
    for (index, op) in ops.iter().enumerate() {
        let name = name_of(op);
        match (op, row_of) {
            (PatchOp::Set(_, value), Some((entry, row))) if *name == display => match display_text(&value.xml) {
                Some(text) => rename = Some(Rename { index, entry, row, name: text }),
                None => outcomes[index] = Some((400, None)),
            },
            _ if *name == display || is_live_name(name) => outcomes[index] = Some(protected()),
            // A resource with no row has no key in `_dav_props`.
            _ if key.is_none() => outcomes[index] = Some((403, None)),
            _ => {
                dead_ops.push(op.clone());
                dead_index.push(index);
            }
        }
    }
    // The lock check (spec 13.4): the resource (RFC 4918 section 7.1: a write lock also guards the properties), and for a
    // rename the folder, which loses one member name and gets another (section 7.4).
    let etags: Vec<_> = lock::etag_pair(target, headers, path, resource).await?.into_iter().collect();
    let mut writes = vec![lock::written(path, resource)];
    if rename.is_some() {
        writes.extend(lock::written_parent(path, resource));
    }
    lock::check(target, headers, writes, &etags).await?;
    // A later `displayname` op wins; an earlier one has the outcome of the rename.
    if let Some(plan) = &rename {
        for (index, op) in ops.iter().enumerate() {
            if index != plan.index && *name_of(op) == display && matches!(op, PatchOp::Set(..)) && outcomes[index].is_none() {
                outcomes[index] = Some((200, None));
            }
        }
        if let Some(refused) = check_rename(target, path, plan).await? {
            outcomes[plan.index] = Some(refused);
        }
    }
    let db = state.cx.db().clone();
    let user_id = user.id.as_str().to_string();
    if let Some(key) = &key {
        let (db, user_id, key, checked) = (db.clone(), user_id.clone(), key.clone(), dead_ops.clone());
        let statuses = blocking(move || DeadProps::check(&db, &user_id, &key, &checked)).await?;
        for ((_, status), index) in statuses.into_iter().zip(&dead_index) {
            outcomes[*index] = Some(dead_outcome(status));
        }
    }
    if !all_good(&outcomes) {
        return Ok(answer(root, path, resource, &ops, outcomes));
    }
    let now = state.clock.now_ms();
    // The count and the bounds are judged again in the transaction of the write (`DeadProps::write_in`): a request of the
    // same user between the check above and the write cannot pass the 64.
    let dead_statuses = match (&rename, key) {
        (None, Some(key)) if !dead_ops.is_empty() => Some(blocking(move || DeadProps::apply(&db, &user_id, &key, &dead_ops, now)).await?),
        (None, _) => None,
        (Some(plan), key) => {
            // The rename and the dead ops are one transaction (RFC 4918 section 9.2): both commit or neither does.
            let dead = key.filter(|_| !dead_ops.is_empty()).map(|key| (key, dead_ops));
            match rename_all(target, path, plan, dead, now).await? {
                Renamed::Done => None,
                Renamed::Refused(refused) => {
                    outcomes[plan.index] = Some(refused);
                    None
                }
                Renamed::DeadRefused(statuses) => Some(statuses),
                // `rename_all` gives a stale row its retry; a second one is a refusal.
                Renamed::Stale => {
                    outcomes[plan.index] = Some((409, None));
                    None
                }
            }
        }
    };
    for ((_, status), index) in dead_statuses.into_iter().flatten().zip(&dead_index) {
        outcomes[*index] = Some(dead_outcome(status));
    }
    Ok(answer(root, path, resource, &ops, outcomes))
}

/// The end of the write of a rename.
enum Renamed {
    /// The row and the dead ops are written.
    Done,
    /// The rename is refused: its outcome. Nothing is written.
    Refused(Outcome),
    /// The dead ops are refused in the transaction: their statuses. Nothing is written.
    DeadRefused(Statuses),
    /// The row changed after it was read. Nothing is written.
    Stale,
}

/// The rename of `plan` and the dead ops `dead` (the key and the ops) in one transaction. A stale row is read again, the
/// checks of [`check_rename`] and the hook run again (plan Task 7 rulings M1 and N4), and the write runs one more time; a
/// second change is [`Renamed::Stale`].
async fn rename_all(
    target: &Target<'_>,
    path: &DavPath,
    plan: &Rename<'_>,
    dead: Option<(String, Vec<PatchOp>)>,
    now: i64,
) -> Result<Renamed, DavError> {
    let first = write_once(target, plan, dead.clone(), now).await?;
    if !matches!(first, Renamed::Stale) {
        return Ok(first);
    }
    let Some(id) = text_of(plan.row, "id") else { return Err(server_error()) };
    let Some(row) = reread(target, plan.entry, id).await? else { return Ok(Renamed::Refused((404, None))) };
    let again = Rename { index: plan.index, entry: plan.entry, row: &row, name: plan.name.clone() };
    if let Some(refused) = check_rename(target, path, &again).await? {
        return Ok(Renamed::Refused(refused));
    }
    write_once(target, &again, dead, now).await
}

/// The row `id` of `entry` read again as the user; `None` for a row that is gone, hidden or soft-deleted.
async fn reread(target: &Target<'_>, entry: &FileEntry, id: &str) -> Result<Option<Row>, DavError> {
    let Some(data) = target.state.cx.as_user(target.user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let (items, id, deleted_at) = (entry.items.clone(), id.to_string(), entry.deleted_at.clone());
    blocking(move || {
        let row = data.get(&items, &id).map_err(|error| read_error(&error))?;
        let live = |row: &Row| deleted_at.as_ref().is_none_or(|column| matches!(row.get(column), None | Some(Value::Null)));
        Ok(row.filter(live))
    })
    .await
}

/// True when each op has passed (no outcome yet, or 200).
pub(crate) fn all_good(outcomes: &[Option<Outcome>]) -> bool {
    outcomes.iter().all(|outcome| outcome.as_ref().is_none_or(|(status, _)| *status == 200))
}

/// The 207 of the outcomes: each op that has no failure gets 200 when all passed, else 424. The propstats keep the order
/// of their first op.
pub(crate) fn answer(
    root: &crate::path::Root,
    path: &DavPath,
    resource: &Resource,
    ops: &[PatchOp],
    outcomes: Vec<Option<Outcome>>,
) -> Response {
    let good = all_good(&outcomes);
    let mut propstats: Vec<PropStat> = Vec::new();
    for (op, outcome) in ops.iter().zip(outcomes) {
        let (status, error) = match outcome {
            Some((200, _)) | None if !good => (FAILED_DEPENDENCY, None),
            Some(outcome) => outcome,
            None => (200, None),
        };
        let prop = (name_of(op).clone(), PropValue::Empty);
        match propstats.iter_mut().find(|propstat| propstat.status == status && propstat.error == error) {
            Some(propstat) => propstat.props.push(prop),
            None => propstats.push(PropStat { status, props: vec![prop], error }),
        }
    }
    let href = if resource.is_collection() { Href::collection(root, path) } else { Href::of(root, path) };
    Multistatus { responses: vec![MsResponse::Props { href, propstats }], sync_token: None }.to_response()
}

/// The refusal of a planned rename before any write: a bad name is 400, no update right is 403 `need-privileges`, a name
/// that another row has in the folder is 409. `None` when the rename can go on.
async fn check_rename(target: &Target<'_>, path: &DavPath, plan: &Rename<'_>) -> Result<Option<Outcome>, DavError> {
    let Target { state, user, .. } = *target;
    if !is_valid_name(&plan.name) {
        return Ok(Some((400, None)));
    }
    let Some(id) = text_of(plan.row, "id").map(str::to_string) else { return Err(server_error()) };
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let (items, set) = (plan.entry.items.clone(), Row::from([(plan.entry.name_field.clone(), Value::Text(plan.name.clone()))]));
    let check_id = id.clone();
    let allowed = blocking(move || match data.can_update(&items, &check_id, &set) {
        Ok(allowed) => Ok(allowed),
        Err(DataError::NotFound) => Ok(false),
        Err(error) => Err(read_error(&error)),
    })
    .await?;
    if !allowed {
        return Ok(Some(need_privileges()));
    }
    // The folder of the row as the client sees it: the root folder of the entry for a root or a shared root (one name),
    // else the folder row above.
    let parent = match path {
        DavPath::Files { names, .. } if names.len() > 1 => text_of(plan.row, &plan.entry.parent).map(str::to_string),
        _ => None,
    };
    let other = row_named(state, user, plan.entry, parent, &plan.name).await?;
    if other.is_some_and(|other| text_of(&other, "id") != Some(id.as_str())) {
        return Ok(Some((409, None)));
    }
    Ok(None)
}

/// One write of a rename as the user: the `beforeWrite` hook of the entry's package, then, in one transaction, the update
/// with the `_version` of `plan.row` and the dead ops `dead` (`PackageData::batch_also` with `DeadProps::write_in`). A
/// refusal of the hook, of the write or of the dead ops is the outcome; a failed hook is the error of the request (500).
/// Nothing is written unless all of it is.
async fn write_once(target: &Target<'_>, plan: &Rename<'_>, dead: Option<(String, Vec<PatchOp>)>, now: i64) -> Result<Renamed, DavError> {
    let Target { state, user, mapping, .. } = *target;
    let entry = plan.entry;
    let Some(id) = text_of(plan.row, "id").map(str::to_string) else { return Err(server_error()) };
    let input = json!({
        "kind": KIND_FILES,
        "entry": entry.name,
        "user": user.id.as_str(),
        "resource": id,
        "create": false,
        "index": {},
        "set": { entry.name_field.clone(): plan.name },
    });
    let answer = match call_hook(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user()).await {
        Ok(answer) => answer,
        Err(DavError::HookRefused { status: 403, .. }) => return Ok(Renamed::Refused(need_privileges())),
        Err(DavError::HookRefused { status: 409, .. }) => return Ok(Renamed::Refused((409, None))),
        // An app quota: the same element as the limits of the dead properties.
        Err(DavError::HookRefused { status: 507, .. }) => return Ok(Renamed::Refused(dead_outcome(507))),
        Err(error) => return Err(error),
    };
    let mut set = Row::from([(entry.name_field.clone(), Value::Text(plan.name.clone()))]);
    set.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))));
    let version = match plan.row.get("_version") {
        Some(Value::Int(version)) => Some(*version),
        _ => None,
    };
    let Some(data) = state.cx.as_user(user.user()) else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let user_id = user.id.as_str().to_string();
    let update = DataOp::Update { collection: entry.items.clone(), id, set, version };
    blocking(move || {
        let written = data.batch_also(vec![update], move |tx| match &dead {
            Some((key, ops)) => DeadProps::write_in(tx, &user_id, key, ops, now),
            None => Ok(Ok(Vec::new())),
        });
        match written {
            Ok(Ok(_)) => Ok(Renamed::Done),
            Ok(Err(statuses)) => Ok(Renamed::DeadRefused(statuses)),
            // Spec 9.5 (plan Task 7 ruling M1): with no `If-Match` the write goes on; `rename_all` reads the row again.
            Err(DataError::Stale) => Ok(Renamed::Stale),
            Err(error) => refusal_of(error).map(Renamed::Refused),
        }
    })
    .await
}

/// The outcome of a refused update of a rename; the error of the request for a fault.
pub(crate) fn refusal_of(error: DataError) -> Result<Outcome, DavError> {
    match error {
        DataError::Rule | DataError::Hook { .. } => Ok(need_privileges()),
        // Another row holds a unique value.
        DataError::Stale | DataError::Conflict => Ok((409, None)),
        DataError::Validation { .. } => Ok((400, None)),
        DataError::NotFound => Ok((404, None)),
        // A fault of the server, also `write_conflict` (503 with `Retry-After`, plan dav-4, Task 3e).
        error => Err(crate::files::write_refusal(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_name_is_text() {
        assert_eq!(display_text("d.txt").as_deref(), Some("d.txt"));
        assert_eq!(display_text(" a&amp;b ").as_deref(), Some("a&b"));
        assert_eq!(display_text("<b xmlns=\"urn:x\">x</b>"), None);
    }

    /// Plan dav-4, Task 3e, fix round 1: the update of a PROPPATCH (a rename, a book, a calendar) whose guarded row
    /// changed in each attempt of the server (`write_conflict`) is 503 with `Retry-After: 1`, not 500. The twin:
    /// `conflict` stays a 409 of the property.
    #[test]
    fn a_write_conflict_of_a_proppatch_is_busy() {
        assert_eq!(refusal_of(DataError::WriteConflict), Err(DavError::Busy { retry_after: 1 }));
        assert_eq!(refusal_of(DataError::Conflict), Ok((409, None)));
    }
}
