//! The flow that makes a parent row of an object entry: a calendar (MKCALENDAR, and the extended MKCOL of a calendar) or
//! an address book (the extended MKCOL of a book) (spec 13.2; plan dav-3 ruling 11, P12; plan dav-4 R-C4; dav-2 ruling
//! 23). The caller reads the body, does the lock check and gives a planned row for each entry of its kind. This flow
//! takes the first entry whose parent collection the user may create in (the `<entry>` segment of the path must name
//! it), counts the live rows that the user owns, runs the `beforeWrite` hook of the parent, and inserts the row with a
//! new ULID. The client's segment of the path is a private property of the user. The insert, the check of the segment
//! and the write of the segment and of the dead properties are one transaction (`batch_also`): two requests for one
//! segment make one row (S23). The count runs again under the gate `new_calendars`, which is held up to the commit
//! (S20, R-C4).

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{PackageName, Row, Value};
use ferrobase_packages::package_data::{DataOp, PackageData};
use serde_json::json;

use crate::auth::server_error;
use crate::caldav::entry::ParentMap;
use crate::dead_props::DeadProps;
use crate::error::{DavError, Precondition};
use crate::files::{allowed, new_row_id, refusal, write_refusal};
use crate::hooks::{HookEvent, HookTarget, call_hook_on};
use crate::methods::Target;
use crate::parent::{data_of, owned_count};
use crate::resolve::blocking;
use crate::xml::read::PatchOp;

/// The planned parent row of one entry: the row with the mapped properties of the body, and the dead properties.
#[derive(Debug, Clone)]
pub(crate) struct Planned {
    /// The name of the entry.
    pub entry: String,
    /// The package of the entry: its hook runs.
    pub package: PackageName,
    /// The parent collection and its columns.
    pub parent: ParentMap,
    /// The columns of the new row, before the hook.
    pub row: Row,
    /// The dead properties of the user.
    pub dead: Vec<PatchOp>,
}

/// The kind of the parent: the hook kind and the codes of the refusals.
pub(crate) struct Kind {
    /// The `kind` of the hook input.
    pub hook: &'static str,
    /// The code of 403 `need-privileges` when the user may create in no entry.
    pub refused: &'static str,
    /// The code of 403 when the path names another entry than the first one that the user may create in.
    pub wrong_entry: &'static str,
    /// The code of 403 at the limit.
    pub limit_code: &'static str,
    /// The most live rows that one user owns in all the entries of the kind.
    pub limit: usize,
}

/// Why the transaction of a new row refused it.
enum Refused {
    /// Another request made a row at the segment first.
    Exists,
    /// A dead property of the body is refused.
    Props,
}

/// `Ok` while `user` owns fewer than `kind.limit` live rows in the parents `parents`.
///
/// # Errors
/// 403 `kind.limit_code` at the limit; the errors of the read.
async fn under_limit(data: &PackageData, parents: &[ParentMap], user: &str, kind: &Kind) -> Result<(), DavError> {
    let (data, parents, user, limit) = (data.clone(), parents.to_vec(), user.to_string(), kind.limit);
    if blocking(move || owned_count(&data, &parents, &user, limit)).await? >= limit {
        return Err(DavError::Status { status: 403, precondition: None, code: kind.limit_code });
    }
    Ok(())
}

/// Makes a parent row at the path of `target`, whose entry segment is `entry_name` and whose parent segment is
/// `segment`. `planned` has a planned row for each entry of the kind, in mapping order. `stale` gives the keys of the
/// segment that MKCOL may leave in place, for the entry at its index in `planned` (`None` when one of them is a row of
/// the home).
///
/// # Errors
/// 403 `kind.refused` when the user may create in no entry, 403 `kind.wrong_entry` for another entry name, 403
/// `kind.limit_code` at the limit, 405 when the segment names a row of the home, the refusals of the hook and of the
/// write; 503 in read-only mode.
pub(crate) async fn make_parent<S>(
    target: &Target<'_>,
    entry_name: &str,
    segment: &str,
    planned: Vec<Planned>,
    kind: &Kind,
    stale: S,
) -> Result<Response, DavError>
where
    S: FnOnce(&PackageData, &PackageDb, usize, &str, &str) -> Result<Option<Vec<String>>, DavError> + Send + 'static,
{
    let Target { state, user, mapping, .. } = *target;
    let own = user.id.as_str().to_string();
    let data = data_of(state, user)?;
    let parents: Vec<ParentMap> = planned.iter().map(|plan| plan.parent.clone()).collect();
    let (probe, probe_planned) = (data.clone(), planned.clone());
    let first = blocking(move || {
        for (index, plan) in probe_planned.iter().enumerate() {
            if allowed(probe.can_create(&plan.parent.collection, &plan.row))? {
                return Ok(Some(index));
            }
        }
        Ok(None)
    })
    .await?;
    let Some((index, plan)) = first.and_then(|index| planned.into_iter().nth(index).map(|plan| (index, plan))) else {
        return Err(DavError::Status { status: 403, precondition: Some(Precondition::dav("need-privileges")), code: kind.refused });
    };
    if plan.entry != entry_name {
        return Err(DavError::Status { status: 403, precondition: None, code: kind.wrong_entry });
    }
    let Planned { entry, package, parent, mut row, dead } = plan;
    // The first count refuses early, before the hook; the second one runs under the gate (S20).
    under_limit(&data, &parents, &own, kind).await?;
    let (stale_data, db, stale_user, stale_segment) = (data.clone(), state.cx.db().clone(), own.clone(), segment.to_string());
    let Some(stale) = blocking(move || stale(&stale_data, &db, index, &stale_user, &stale_segment)).await? else {
        return Err(refusal(405, "dav_exists"));
    };
    let set_json: serde_json::Map<String, serde_json::Value> =
        row.iter().map(|(key, value)| (key.clone(), serde_json::to_value(value).unwrap_or(serde_json::Value::Null))).collect();
    let input = json!({
        "kind": kind.hook,
        "entry": entry,
        "user": own,
        "resource": null,
        "create": true,
        "index": {},
        "set": set_json,
    });
    let answer = call_hook_on(state, mapping, &package, HookEvent::BeforeWrite, input, &user.user(), HookTarget::Parent).await?;
    row.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))));
    let id = new_row_id(state)?;
    row.insert("id".to_string(), Value::Text(id.clone()));
    let key = format!("{entry}:{id}");
    let (segment, now) = (segment.to_string(), state.clock.now_ms());
    let insert = DataOp::Insert { collection: parent.collection, row };
    // S20, R-C4: one gate for the new calendars and the new books holds each other MKCALENDAR and MKCOL between the
    // second count and the commit of the insert. The also step of the insert cannot read a collection (the scope of the
    // package), so the count cannot run in its transaction.
    let gate = state.new_calendars.enter().await;
    under_limit(&data, &parents, &own, kind).await?;
    // S23: the keys of the segment are read again in the transaction of the insert. A key that the read above did not
    // find as stale is a row that another request made: the insert rolls back.
    let insert_with_keys = move || {
        Ok(data.batch_also(vec![insert], move |tx| {
            let keys = DeadProps::find_segment_in(tx, &own, &entry, &segment)?;
            if keys.iter().any(|found| !stale.contains(found)) {
                return Ok(Err(Refused::Exists));
            }
            for old in &stale {
                DeadProps::clear_segment_in(tx, &own, old)?;
            }
            DeadProps::set_segment_in(tx, &own, &key, &segment, now)?;
            if !dead.is_empty() && DeadProps::write_in(tx, &own, &key, &dead, now)?.is_err() {
                return Ok(Err(Refused::Props));
            }
            Ok(Ok(()))
        }))
    };
    let written = gate.run(insert_with_keys).await?;
    match written {
        Ok(Ok(_)) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::CREATED;
            Ok(response)
        }
        Ok(Err(Refused::Exists)) => Err(refusal(405, "dav_exists")),
        Ok(Err(Refused::Props)) => Err(DavError::Status { status: 403, precondition: None, code: "dav_mkcol_props" }),
        Err(error) => Err(write_refusal(&error)),
    }
}

/// The item at `index` of `items`; none is a fault of the server.
pub(crate) fn at<T>(items: &[T], index: usize) -> Result<&T, DavError> {
    items.get(index).ok_or_else(server_error)
}
