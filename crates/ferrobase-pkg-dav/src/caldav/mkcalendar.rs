//! MKCALENDAR (RFC 4791 section 5.3.1) and the extended MKCOL of a calendar (RFC 5689; spec 13.2; plan ruling 11, P12;
//! dav-2 ruling 23). A new calendar is a parent row that the act-as-user handle inserts, with `owner` the user and the
//! mapped properties of the body; each other property of the body is a dead property of the user. Its entry is the first
//! entry of the mapping whose parent collection the user may create in: the `<entry>` segment of the path must name it
//! (else 403). The row has a new ULID; the client's segment of the path is a private property of the user, so that the
//! resolver finds the calendar at it. The insert, the check of the segment and the write of the segment and of the dead
//! properties are one transaction (`batch_also`): two requests for one segment make one row (S23).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use ferrobase_data::schema::Collection;
use ferrobase_data::{FieldType, Row, Value};
use ferrobase_packages::package_data::{DataOp, PackageData};
use serde_json::json;

use crate::caldav::entry::CalendarEntryTyped;
use crate::caldav::home::{data_of, owned_count, stale_segment_keys};
use crate::caldav::props::{is_calendar_name, timezone_values, zones_of};
use crate::dead_props::DeadProps;
use crate::error::{DavError, Precondition};
use crate::files::allowed;
use crate::files::{new_row_id, refusal, write_refusal};
use crate::hooks::{HookEvent, HookTarget, KIND_CALENDARS, call_hook_on};
use crate::mapping::Mapping;
use crate::methods::proppatch::display_text;
use crate::methods::{Target, lock};
use crate::path::DavPath;
use crate::resolve::{Resource, blocking, read_error};
use crate::xml::names::{NS_APPLE, NS_CALDAV, NS_DAV, PropName};
use crate::xml::read::{PatchOp, RequestBody, XmlValue, read_body};

/// The most live calendars that one user owns in all the calendar entries (plan ruling P12).
pub const MAX_CALENDARS: usize = 1000;

/// The name of a new calendar whose body has no `displayname`.
const DEFAULT_NAME: &str = "Calendar";

/// The resource types of a calendar.
fn calendar_types() -> [PropName; 2] {
    [PropName::dav("collection"), PropName::new(NS_CALDAV, "calendar")]
}

/// Why the transaction of a new calendar refused it.
enum Refused {
    /// Another request made a calendar at the segment first.
    Exists,
    /// A dead property of the body is refused.
    Props,
}

/// The properties of the `set` of a MKCALENDAR body; an empty body has none.
///
/// # Errors
/// 413 for a body over `maxXmlBytes`; 400 for a body that does not parse; 415 for a body of another kind.
async fn set_of(target: &Target<'_>, body: Body) -> Result<Vec<(PropName, XmlValue)>, DavError> {
    let state = target.state;
    let bytes = axum::body::to_bytes(body, state.settings.max_xml_bytes).await.map_err(|_| refusal(413, "dav_xml_too_large"))?;
    match read_body(&bytes, state.settings.xml_limits())? {
        None => Ok(Vec::new()),
        Some(RequestBody::Mkcol { resource_types, set }) if resource_types == calendar_types() => Ok(set),
        Some(_) => Err(refusal(415, "dav_mkcalendar_body")),
    }
}

/// The answer of a `MKCALENDAR` at the path of `target` with `body`.
///
/// # Errors
/// As [`make_calendar`]; 403 at a path that is not a calendar path; 405 when the path has a resource.
pub async fn mkcalendar(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    if !matches!(target.path, DavPath::Calendar { .. }) {
        return Err(refusal(403, "dav_mkcalendar_path"));
    }
    if !matches!(target.resource, Resource::Missing { .. }) {
        return Err(refusal(405, "dav_exists"));
    }
    let set = set_of(target, body).await?;
    make_calendar(target, headers, set).await
}

/// The answer of an extended MKCOL (RFC 5689) at a calendar path: a body whose resource types are `collection` and
/// `calendar` makes a calendar with the other properties of its `set`; a plain MKCOL (no body) or another resource type
/// is 403.
///
/// # Errors
/// As [`make_calendar`]; 403 as above; 405 when the path has a resource.
pub async fn mkcol_calendar(target: &Target<'_>, headers: &HeaderMap, body: Body) -> Result<Response, DavError> {
    if !matches!(target.resource, Resource::Missing { .. }) {
        return Err(refusal(405, "dav_exists"));
    }
    let state = target.state;
    let bytes = axum::body::to_bytes(body, state.settings.max_xml_bytes).await.map_err(|_| refusal(413, "dav_xml_too_large"))?;
    let kind = || DavError::Status { status: 403, precondition: Some(Precondition::dav("valid-resourcetype")), code: "dav_mkcol_kind" };
    match read_body(&bytes, state.settings.xml_limits()) {
        Ok(Some(RequestBody::Mkcol { resource_types, set })) => {
            let mut types = resource_types;
            types.sort_by(|a, b| (a.ns.as_str(), a.local.as_str()).cmp(&(b.ns.as_str(), b.local.as_str())));
            types.dedup();
            let mut want = calendar_types().to_vec();
            want.sort_by(|a, b| (a.ns.as_str(), a.local.as_str()).cmp(&(b.ns.as_str(), b.local.as_str())));
            if types != want {
                return Err(kind());
            }
            make_calendar(target, headers, set).await
        }
        Ok(None) => Err(kind()),
        Ok(Some(_)) => Err(refusal(415, "dav_mkcol_body")),
        Err(error) => Err(error),
    }
}

/// The columns of a new calendar of `entry` for the properties `set`, and the dead properties of the user: `displayname`
/// (else [`DEFAULT_NAME`]), `calendar-description`, `calendar-color`, `calendar-order` and `calendar-timezone` (the zone of
/// its VTIMEZONE) go to their columns when the entry maps them; another live property of a calendar is left out (the
/// server gives its value); each other property is a dead property.
///
/// # Errors
/// 400 for a value that is not text; 403 `valid-calendar-data` for a `calendar-timezone` with no known zone.
fn columns_of(
    entry: &CalendarEntryTyped,
    def: Option<&Collection>,
    user: &str,
    set: &[(PropName, XmlValue)],
    zones: &[Option<String>],
) -> Result<(Row, Vec<PatchOp>), DavError> {
    let parent = &entry.parent;
    let mut row = Row::from([(parent.owner.clone(), Value::Text(user.to_string()))]);
    if let Some(name) = &parent.name {
        row.insert(name.clone(), Value::Text(DEFAULT_NAME.to_string()));
    }
    let mut dead = Vec::new();
    for (index, (name, value)) in set.iter().enumerate() {
        let column = match (name.ns.as_str(), name.local.as_str()) {
            (NS_DAV, "displayname") => parent.name.as_ref(),
            (NS_CALDAV, "calendar-description") => parent.description.as_ref(),
            (NS_APPLE, "calendar-color") => parent.color.as_ref(),
            (NS_APPLE, "calendar-order") => parent.order.as_ref(),
            (NS_CALDAV, "calendar-timezone") => parent.timezone.as_ref(),
            _ => None,
        };
        let Some(column) = column else {
            if !is_calendar_name(name) && !crate::props::is_live_name(name) {
                dead.push(PatchOp::Set(name.clone(), value.clone()));
            }
            continue;
        };
        let text = display_text(&value.xml).ok_or_else(|| refusal(400, "dav_mkcalendar_value"))?;
        let stored = match name.local.as_str() {
            "calendar-timezone" => Value::Text(zones.get(index).cloned().flatten().ok_or(DavError::Status {
                status: 403,
                precondition: Some(Precondition::caldav("valid-calendar-data")),
                code: "dav_mkcalendar_timezone",
            })?),
            _ if matches!(def.and_then(|def| def.fields.get(column)).map(|field| &field.field_type), Some(FieldType::Int)) => {
                Value::Int(text.parse::<i64>().map_err(|_| refusal(400, "dav_mkcalendar_value"))?)
            }
            _ => Value::Text(text),
        };
        row.insert(column.clone(), stored);
    }
    Ok((row, dead))
}

/// `Ok` while `user` owns fewer than [`MAX_CALENDARS`] live calendars in all the calendar entries of `mapping` (P12).
///
/// # Errors
/// 403 `dav_calendar_limit` at the limit; the errors of the read.
async fn over_limit(data: &PackageData, mapping: &Mapping, user: &str) -> Result<(), DavError> {
    let (data, entries, user) = (data.clone(), mapping.calendars.clone(), user.to_string());
    if blocking(move || owned_count(&data, &entries, &user, MAX_CALENDARS)).await? >= MAX_CALENDARS {
        return Err(DavError::Status { status: 403, precondition: None, code: "dav_calendar_limit" });
    }
    Ok(())
}

/// Makes a calendar at the calendar path of `target` with the properties `set` (ruling 11).
///
/// # Errors
/// 403 for another entry name than the first one that the user may create in (or none), 403 `dav_calendar_limit` at
/// [`MAX_CALENDARS`] (P12), 405 when the segment names a calendar of the home, 423 for a lock, the refusals of the hook
/// and of the write; 503 in read-only mode.
pub async fn make_calendar(target: &Target<'_>, headers: &HeaderMap, set: Vec<(PropName, XmlValue)>) -> Result<Response, DavError> {
    let Target { state, user, mapping, path, resource, .. } = *target;
    let DavPath::Calendar { entry: entry_name, parent: segment, .. } = path else { return Err(refusal(403, "dav_mkcalendar_path")) };
    lock::check(target, headers, vec![lock::written(path, resource)], &[]).await?;
    let own = user.id.as_str().to_string();
    let data = data_of(state, user)?;
    let (def_data, entries) = (data.clone(), mapping.calendars.clone());
    let defs = blocking(move || {
        entries
            .iter()
            .map(|entry| def_data.collection_def(&entry.parent.collection).map_err(|error| read_error(&error)))
            .collect::<Result<Vec<_>, _>>()
    })
    .await?;
    // The zone of `calendar-timezone` is parsed once, in `resolve::blocking` (S35).
    let zones = zones_of(timezone_values(set.iter().map(|(name, value)| (name, Some(value.xml.as_str()))))).await?;
    // The columns of each entry.
    let mut planned: Vec<(Arc<CalendarEntryTyped>, Row, Vec<PatchOp>)> = Vec::new();
    for (entry, def) in mapping.calendars.iter().zip(&defs) {
        let (row, dead) = columns_of(entry, def.as_ref(), &own, &set, &zones)?;
        planned.push((entry.clone(), row, dead));
    }
    let (probe, probe_planned) = (data.clone(), planned.clone());
    let first = blocking(move || {
        for (index, (entry, row, _)) in probe_planned.iter().enumerate() {
            if allowed(probe.can_create(&entry.parent.collection, row))? {
                return Ok(Some(index));
            }
        }
        Ok(None)
    })
    .await?;
    let Some((entry, mut row, dead)) = first.and_then(|index| planned.into_iter().nth(index)) else {
        return Err(DavError::Status {
            status: 403,
            precondition: Some(Precondition::dav("need-privileges")),
            code: "dav_mkcalendar_refused",
        });
    };
    if entry.name != *entry_name {
        return Err(DavError::Status { status: 403, precondition: None, code: "dav_mkcalendar_entry" });
    }
    // The first count refuses early, before the hook; the second one runs under the gate (S20).
    over_limit(&data, mapping, &own).await?;
    let (stale_data, db, stale_entry, stale_user, stale_segment) =
        (data.clone(), state.cx.db().clone(), entry.clone(), own.clone(), segment.clone());
    let Some(stale) = blocking(move || stale_segment_keys(&stale_data, &db, &stale_entry, &stale_user, &stale_segment)).await? else {
        return Err(refusal(405, "dav_exists"));
    };
    let set_json: serde_json::Map<String, serde_json::Value> =
        row.iter().map(|(key, value)| (key.clone(), serde_json::to_value(value).unwrap_or(serde_json::Value::Null))).collect();
    let input = json!({
        "kind": KIND_CALENDARS,
        "entry": entry.name,
        "user": own,
        "resource": null,
        "create": true,
        "index": {},
        "set": set_json,
    });
    let answer = call_hook_on(state, mapping, &entry.package, HookEvent::BeforeWrite, input, &user.user(), HookTarget::Parent).await?;
    row.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value))));
    let id = new_row_id(state)?;
    row.insert("id".to_string(), Value::Text(id.clone()));
    let key = format!("{}:{id}", entry.name);
    let (entry_name, segment, now) = (entry.name.clone(), segment.clone(), state.clock.now_ms());
    let insert = DataOp::Insert { collection: entry.parent.collection.clone(), row };
    // S20: the gate holds each other MKCALENDAR between the second count and the commit of the insert. The also step of
    // the insert cannot read a collection (the scope of the package), so the count cannot run in its transaction.
    let gate = state.new_calendars.enter().await;
    over_limit(&data, mapping, &own).await?;
    // S23: the keys of the segment are read again in the transaction of the insert. A key that the read above did not
    // find as stale is a calendar that another request made: the insert rolls back.
    let insert_with_keys = move || {
        Ok(data.batch_also(vec![insert], move |tx| {
            let keys = DeadProps::find_segment_in(tx, &own, &entry_name, &segment)?;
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
