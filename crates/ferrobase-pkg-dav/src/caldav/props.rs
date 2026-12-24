//! The properties of a calendar (spec 14.1) and its PROPPATCH (spec 13.2): the live properties and their values, the
//! VTIMEZONE of `calendar-timezone`, the color of a member (S10), and the write of a mapped property to the parent row or
//! to the members row of the user.

use ferrobase_data::schema::Collection;
use ferrobase_data::{Expr, FieldType, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataOp, PackageData};
use serde_json::json;

use calcard::common::timezone::Tz;
use ferrobase_auth::basic::VerifiedUser;

use crate::state::DavState;
use calcard::icalendar::{ICalendar, ICalendarProperty};

use crate::caldav::home::CalendarRef;
use crate::dead_props::DeadProps;
use crate::error::DavError;
use crate::files::allowed;
use crate::hooks::{HookEvent, HookTarget, KIND_CALENDARS, call_hook_on};
use crate::methods::proppatch::{Outcome, all_good, answer, dead_outcome, display_text, name_of, need_privileges, protected, refusal_of};
use crate::methods::{Target, lock};
use crate::parent::data_of;
use crate::privileges::Privileges;
use crate::resolve::{blocking, read_error, text_of};
use crate::xml::names::{NS_APPLE, NS_CALDAV, NS_CALSERVER, NS_DAV, PropName};
use crate::xml::read::PatchOp;
use crate::xml::write::PropValue;

/// The live properties of a calendar (spec 14.1), with `DAV:sync-token` ([`is_calendar_name`]). The values of `getctag`
/// and `sync-token` are read by `crate::sync::calendar_values` (spec 17.3).
pub const CALENDAR_NAMES: [(&str, &str); 18] = [
    (NS_DAV, "resourcetype"),
    (NS_DAV, "displayname"),
    (NS_DAV, "current-user-principal"),
    (NS_DAV, "current-user-privilege-set"),
    (NS_DAV, "supported-report-set"),
    (NS_DAV, "owner"),
    (NS_CALDAV, "calendar-description"),
    (NS_APPLE, "calendar-color"),
    (NS_APPLE, "calendar-order"),
    (NS_CALDAV, "calendar-timezone"),
    (NS_CALDAV, "supported-calendar-component-set"),
    (NS_CALDAV, "supported-calendar-data"),
    (NS_CALDAV, "max-resource-size"),
    (NS_CALDAV, "max-instances"),
    (NS_CALDAV, "min-date-time"),
    (NS_CALDAV, "max-date-time"),
    (NS_CALDAV, "schedule-calendar-transp"),
    (NS_CALSERVER, "getctag"),
];

/// The first time that a calendar serves (spec 14.1).
pub const MIN_DATE_TIME: &str = "19000101T000000Z";

/// The last time that a calendar serves (spec 14.1).
pub const MAX_DATE_TIME: &str = "21001231T235959Z";

/// [`MIN_DATE_TIME`] in seconds since 1970: the start of the observances of a built VTIMEZONE.
const MIN_SECONDS: i64 = -2_208_988_800;

/// [`MAX_DATE_TIME`] in seconds since 1970: the end of the observances of a built VTIMEZONE.
const MAX_SECONDS: i64 = 4_133_980_799;

/// The reports of a calendar (spec 14.1).
const CALENDAR_REPORTS: &str = "<D:supported-report><D:report><C:calendar-query/></D:report></D:supported-report>\
<D:supported-report><D:report><C:calendar-multiget/></D:report></D:supported-report>\
<D:supported-report><D:report><C:free-busy-query/></D:report></D:supported-report>\
<D:supported-report><D:report><D:sync-collection/></D:report></D:supported-report>";

/// The prefix of a calendar text that `dav` builds.
const PRODID: &str = "-//ferrobase//dav//EN";

/// True for a live property of a calendar.
#[must_use]
pub fn is_calendar_name(name: &PropName) -> bool {
    CALENDAR_NAMES.iter().any(|(ns, local)| name.ns == *ns && name.local == *local) || *name == PropName::dav("sync-token")
}

/// The names of the calendar properties that a calendar serves: [`CALENDAR_NAMES`] and `DAV:sync-token`.
#[must_use]
pub fn calendar_names() -> Vec<PropName> {
    let mut names: Vec<PropName> = CALENDAR_NAMES.iter().map(|(ns, local)| PropName::new(ns, local)).collect();
    names.push(PropName::dav("sync-token"));
    names
}

/// A VCALENDAR with the VTIMEZONE of the zone `zone` from [`MIN_DATE_TIME`] to [`MAX_DATE_TIME`]; `None` for a zone that
/// is not known.
#[must_use]
pub fn timezone_text(zone: &str) -> Option<String> {
    let empty = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{PRODID}\r\nEND:VCALENDAR\r\n");
    let mut calendar = ICalendar::parse(&empty).ok()?;
    calendar.add_timezone(zone, MIN_SECONDS, MAX_SECONDS)?;
    Some(calendar.to_string())
}

/// The IANA name of the zone of the first VTIMEZONE of the calendar text `text`; `None` when the text fails the
/// structure check (S15: it runs before `calcard`), has no VTIMEZONE, or its TZID is not a known zone. A client text:
/// the caller runs it in `resolve::blocking` (spec 7.3, S35), as [`zones_of`] does.
#[must_use]
pub fn zone_of(text: &str) -> Option<String> {
    super::scan::scan(text).ok()?;
    let calendar = ICalendar::parse(text).ok()?;
    let tzid = calendar
        .timezones()
        .find_map(|component| component.property(&ICalendarProperty::Tzid).and_then(|entry| entry.values.first()?.as_text()))?
        .to_string();
    match tzid.parse::<Tz>() {
        Ok(zone @ Tz::Tz(_)) => zone.name().map(std::borrow::Cow::into_owned),
        _ => None,
    }
}

/// True for `calendar-timezone`.
fn is_timezone(name: &PropName) -> bool {
    name.ns == NS_CALDAV && name.local == "calendar-timezone"
}

/// The zone of each `calendar-timezone` value of `values`: the XML of the value of a set of `calendar-timezone`, `None`
/// for another property; the zone is `None` for another property and for a value with no known zone ([`zone_of`]). The
/// parses run once for each request, in `resolve::blocking` (spec 7.3; S35: a panic of `calcard` is a 500 of this
/// request), before the loops that use them.
///
/// # Errors
/// 500 for a panic of the parse.
pub(crate) async fn zones_of(values: Vec<Option<String>>) -> Result<Vec<Option<String>>, DavError> {
    blocking(move || Ok(values.into_iter().map(|xml| zone_of(&display_text(&xml?)?)).collect())).await
}

/// The XML of each set of `calendar-timezone` in `set`, for [`zones_of`].
pub(crate) fn timezone_values<'a>(set: impl Iterator<Item = (&'a PropName, Option<&'a str>)>) -> Vec<Option<String>> {
    set.map(|(name, xml)| xml.filter(|_| is_timezone(name)).map(str::to_string)).collect()
}

/// The VTIMEZONE text of the zone of `calendar` (the `calendar-timezone` value), built in `resolve::blocking` (spec 7.3):
/// `None` for a calendar with no zone or a zone that is not known.
///
/// # Errors
/// 500 for a panic of the build.
pub(crate) async fn calendar_timezone(calendar: &CalendarRef) -> Result<Option<String>, DavError> {
    let Some(zone) = column_text(calendar, calendar.entry.parent.timezone.as_ref()) else { return Ok(None) };
    blocking(move || Ok(timezone_text(&zone))).await
}

/// What the values of the properties of a calendar need, besides the calendar.
pub(crate) struct CalendarContext<'a> {
    /// The calendar.
    pub(crate) calendar: &'a CalendarRef,
    /// The color of the members row of the user, when the user is a member who is not the owner and the row has one.
    pub(crate) member_color: Option<String>,
    /// The VTIMEZONE text of the zone of the calendar ([`calendar_timezone`]), when the request names
    /// `calendar-timezone`.
    pub(crate) timezone: Option<String>,
    /// `maxObjectBytes`.
    pub(crate) max_object_bytes: u64,
    /// `maxSeriesInstances`.
    pub(crate) max_instances: usize,
}

/// The value of a text column of the parent row; `None` for no column, no value and an empty text.
fn column_text(calendar: &CalendarRef, column: Option<&String>) -> Option<String> {
    let column = column?;
    match calendar.row.get(column) {
        Some(Value::Text(text)) if !text.is_empty() => Some(text.clone()),
        Some(Value::Int(value)) => Some(value.to_string()),
        _ => None,
    }
}

impl CalendarContext<'_> {
    /// The value of the calendar property `name`, which [`calendar_names`] holds; `None` when the calendar has no value.
    pub(crate) fn value(&self, name: &PropName) -> Option<PropValue> {
        let calendar = self.calendar;
        let parent = &calendar.entry.parent;
        match (name.ns.as_str(), name.local.as_str()) {
            (NS_DAV, "resourcetype") => {
                Some(PropValue::ResourceType(vec![PropName::dav("collection"), PropName::new(NS_CALDAV, "calendar")]))
            }
            (NS_DAV, "displayname") => column_text(calendar, parent.name.as_ref()).map(PropValue::Text),
            (NS_DAV, "supported-report-set") => Some(PropValue::Xml(CALENDAR_REPORTS.to_string())),
            (NS_CALDAV, "calendar-description") => column_text(calendar, parent.description.as_ref()).map(PropValue::Text),
            (NS_APPLE, "calendar-color") => {
                self.member_color.clone().or_else(|| column_text(calendar, parent.color.as_ref())).map(PropValue::Text)
            }
            (NS_APPLE, "calendar-order") => column_text(calendar, parent.order.as_ref()).map(PropValue::Text),
            (NS_CALDAV, "calendar-timezone") => self.timezone.clone().map(PropValue::Text),
            (NS_CALDAV, "supported-calendar-component-set") => {
                let comps = calendar.entry.components.iter().map(|name| format!("<C:comp name=\"{name}\"/>")).collect();
                Some(PropValue::Xml(comps))
            }
            (NS_CALDAV, "supported-calendar-data") => {
                Some(PropValue::Xml("<C:calendar-data content-type=\"text/calendar\" version=\"2.0\"/>".to_string()))
            }
            (NS_CALDAV, "max-resource-size") => Some(PropValue::Text(self.max_object_bytes.to_string())),
            (NS_CALDAV, "max-instances") => Some(PropValue::Text(self.max_instances.to_string())),
            (NS_CALDAV, "min-date-time") => Some(PropValue::Text(MIN_DATE_TIME.to_string())),
            (NS_CALDAV, "max-date-time") => Some(PropValue::Text(MAX_DATE_TIME.to_string())),
            (NS_CALDAV, "schedule-calendar-transp") => Some(PropValue::Xml("<C:opaque/>".to_string())),
            _ => None,
        }
    }
}

/// The members row of `user` for the calendar `calendar`, when the entry has members and the user is not the owner.
fn member_row(data: &PackageData, calendar: &CalendarRef, user: &str) -> Result<Option<Row>, DavError> {
    let Some(members) = &calendar.entry.parent.members else { return Ok(None) };
    if calendar.is_owned_by(user) {
        return Ok(None);
    }
    let eq = |column: &str, text: &str| {
        Expr::Eq(Box::new(Expr::Field(column.to_string())), Box::new(Expr::Value(Scalar::Text(text.to_string()))))
    };
    let filter = Expr::And(vec![eq(&members.parent, &calendar.parent_id), eq(&members.user, user)]);
    let rows = data.find(&members.collection, Some(&filter), &[], Some(1)).map_err(|error| read_error(&error))?;
    Ok(rows.into_iter().next())
}

/// The color of the members row of `user` for `calendar` (S10): `None` when the user owns the calendar, the members map
/// has no `color`, or the row has no color.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage or a context with no data parts.
pub(crate) async fn member_color(state: &DavState, user: &VerifiedUser, calendar: &CalendarRef) -> Result<Option<String>, DavError> {
    let Some(column) = calendar.entry.parent.members.as_ref().and_then(|members| members.color.clone()) else { return Ok(None) };
    let data = data_of(state, user)?;
    let (calendar, user) = (calendar.clone(), user.id.as_str().to_string());
    blocking(move || Ok(member_row(&data, &calendar, &user)?.and_then(|row| text_of(&row, &column).map(str::to_string)))).await
}

/// The privileges of `user` on `calendar` (spec 12; ruling 10): `read` from the read rule of the parent row; `write-content`,
/// `bind` and `unbind` from the probe of the object collection; `write-properties` from the update rule of the parent row.
///
/// # Errors
/// 503 for a stopped read; 500 for a fault of the storage (S31: never a privilege).
pub(crate) fn privileges_of_calendar(data: &PackageData, calendar: &CalendarRef) -> Result<Privileges, DavError> {
    let parent = &calendar.entry.parent;
    let read = allowed(data.can_read(&parent.collection, &calendar.parent_id))?;
    let name = parent.name.as_ref().unwrap_or(&parent.owner);
    let same = Row::from([(name.clone(), calendar.row.get(name).cloned().unwrap_or(Value::Null))]);
    let write_properties = allowed(data.can_update(&parent.collection, &calendar.parent_id, &same))?;
    let write = !calendar.read_only;
    Ok(Privileges { read, write_content: write, bind: write, unbind: write, write_properties })
}

/// The column that a mapped property of a calendar writes, and whether the member row takes it.
#[derive(Debug, Clone, PartialEq)]
enum Column {
    /// A column of the parent row.
    Parent(String),
    /// The color column of the members row of the user.
    Member(String),
    /// No column the user may write: the color of a calendar of another user when the members map has no `color` (S10).
    Refused,
}

/// The column of the mapped property `name` for `user`; `None` for a property that the entry does not map. The color of
/// a calendar of another user is the color of the members row, never the color of the calendar row (S10): with no
/// `color` in the members map it is [`Column::Refused`].
fn column_of(calendar: &CalendarRef, user: &str, name: &PropName) -> Option<Column> {
    let parent = &calendar.entry.parent;
    let column = match (name.ns.as_str(), name.local.as_str()) {
        (NS_DAV, "displayname") => parent.name.clone(),
        (NS_CALDAV, "calendar-description") => parent.description.clone(),
        (NS_APPLE, "calendar-color") if !calendar.is_owned_by(user) => {
            let member = parent.members.as_ref().and_then(|members| members.color.clone());
            return Some(member.map_or(Column::Refused, Column::Member));
        }
        (NS_APPLE, "calendar-color") => parent.color.clone(),
        (NS_APPLE, "calendar-order") => parent.order.clone(),
        (NS_CALDAV, "calendar-timezone") => parent.timezone.clone(),
        _ => None,
    };
    column.map(Column::Parent)
}

/// The stored value of a set of the mapped property `name` with the XML `xml`, for the column `column` of `def`; `None`
/// for a value that the column cannot take. `zone` is the zone of a `calendar-timezone` value, from [`zones_of`].
fn stored_value(name: &PropName, xml: &str, def: Option<&Collection>, column: &str, zone: Option<&String>) -> Option<Value> {
    if is_timezone(name) {
        return zone.cloned().map(Value::Text);
    }
    let text = display_text(xml)?;
    match def.and_then(|def| def.fields.get(column)).map(|field| &field.field_type) {
        Some(FieldType::Int) => text.parse::<i64>().ok().map(Value::Int),
        _ => Some(Value::Text(text)),
    }
}

/// The writes that the ops of a calendar PROPPATCH make: the set of the parent row and of the members row, each with the
/// index of each op that gives it a column.
#[derive(Debug, Default)]
struct Plan {
    parent: Row,
    parent_ops: Vec<usize>,
    member: Row,
    member_ops: Vec<usize>,
}

/// The answer of a `PROPPATCH` of a calendar (spec 13.2, 14.1). A mapped property writes its column of the parent row
/// through the act-as-user handle (403 `need-privileges` when the update rule refuses); `calendar-color` of a member who
/// is not the owner writes the members row of the user (S10); another live property is protected; each other property
/// is a dead property of the user. All the ops apply in one transaction or none.
///
/// # Errors
/// A hook that failed (500); the refusals of the reads.
pub(crate) async fn proppatch_calendar(
    target: &Target<'_>,
    headers: &axum::http::HeaderMap,
    ops: Vec<PatchOp>,
    calendar: &CalendarRef,
) -> Result<axum::response::Response, DavError> {
    let Target { state, user, mapping, root, path, resource } = *target;
    let own = user.id.as_str().to_string();
    let data = data_of(state, user)?;
    let (def_data, collection) = (data.clone(), calendar.entry.parent.collection.clone());
    let def = blocking(move || def_data.collection_def(&collection).map_err(|error| read_error(&error))).await?;
    let member = if ops.iter().any(|op| matches!(column_of(calendar, &own, name_of(op)), Some(Column::Member(_)))) {
        let (data, calendar, own) = (data.clone(), calendar.clone(), own.clone());
        blocking(move || member_row(&data, &calendar, &own)).await?
    } else {
        None
    };
    let zones = zones_of(timezone_values(ops.iter().map(|op| match op {
        PatchOp::Set(name, value) => (name, Some(value.xml.as_str())),
        PatchOp::Remove(name) => (name, None),
    })))
    .await?;
    let mut outcomes: Vec<Option<Outcome>> = vec![None; ops.len()];
    let (mut dead_ops, mut dead_index) = (Vec::new(), Vec::new());
    let mut plan = Plan::default();
    for (index, op) in ops.iter().enumerate() {
        let name = name_of(op);
        let zone = zones.get(index).and_then(Option::as_ref);
        let value = |column: &str| match op {
            PatchOp::Set(_, value) => stored_value(name, &value.xml, def.as_ref(), column, zone),
            PatchOp::Remove(_) => Some(Value::Null),
        };
        match column_of(calendar, &own, name) {
            Some(Column::Parent(column)) => match value(&column) {
                Some(value) => {
                    plan.parent.insert(column, value);
                    plan.parent_ops.push(index);
                }
                None => outcomes[index] = Some((400, None)),
            },
            Some(Column::Member(column)) => match (value(&column), &member) {
                (Some(value), Some(_)) => {
                    plan.member.insert(column, value);
                    plan.member_ops.push(index);
                }
                (None, _) => outcomes[index] = Some((400, None)),
                (Some(_), None) => outcomes[index] = Some(need_privileges()),
            },
            Some(Column::Refused) => outcomes[index] = Some(need_privileges()),
            None if is_calendar_name(name) || crate::props::is_live_name(name) => outcomes[index] = Some(protected()),
            None => {
                dead_ops.push(op.clone());
                dead_index.push(index);
            }
        }
    }
    let etags: Vec<_> = lock::etag_pair(target, headers, path, resource).await?.into_iter().collect();
    lock::check(target, headers, vec![lock::written(path, resource)], &etags).await?;
    let member_id = member.as_ref().and_then(|row| text_of(row, "id")).map(str::to_string);
    let parent_collection = calendar.entry.parent.collection.clone();
    let members_collection = calendar.entry.parent.members.as_ref().map(|members| members.collection.clone());
    {
        let (data, id, set, member_id, member_set, members_collection) = (
            data.clone(),
            calendar.parent_id.clone(),
            plan.parent.clone(),
            member_id.clone(),
            plan.member.clone(),
            members_collection.clone(),
        );
        let collection = parent_collection.clone();
        let (parent_ok, member_ok) = blocking(move || {
            let parent_ok = set.is_empty() || allowed(data.can_update(&collection, &id, &set))?;
            let member_ok = match (member_id, members_collection) {
                (Some(member_id), Some(members)) if !member_set.is_empty() => allowed(data.can_update(&members, &member_id, &member_set))?,
                _ => true,
            };
            Ok((parent_ok, member_ok))
        })
        .await?;
        for (ok, indexes) in [(parent_ok, &plan.parent_ops), (member_ok, &plan.member_ops)] {
            for index in indexes.iter().filter(|_| !ok) {
                outcomes[*index] = Some(need_privileges());
            }
        }
    }
    let key = calendar.props_key();
    if !dead_ops.is_empty() {
        let (db, own, key, checked_ops) = (state.cx.db().clone(), own.clone(), key.clone(), dead_ops.clone());
        let statuses = blocking(move || DeadProps::check(&db, &own, &key, &checked_ops)).await?;
        for ((_, status), index) in statuses.into_iter().zip(&dead_index) {
            outcomes[*index] = Some(dead_outcome(status));
        }
    }
    if !all_good(&outcomes) {
        return Ok(answer(root, path, resource, &ops, outcomes));
    }
    let mut parent_set = plan.parent.clone();
    if !parent_set.is_empty() {
        let set_json: serde_json::Map<String, serde_json::Value> =
            parent_set.iter().map(|(key, value)| (key.clone(), serde_json::to_value(value).unwrap_or(serde_json::Value::Null))).collect();
        let input = json!({
            "kind": KIND_CALENDARS,
            "entry": calendar.entry.name,
            "user": own,
            "resource": calendar.parent_id,
            "create": false,
            "index": {},
            "set": set_json,
        });
        let hook =
            call_hook_on(state, mapping, &calendar.entry.package, HookEvent::BeforeWrite, input, &user.user(), HookTarget::Parent).await;
        match hook {
            Ok(answer) => parent_set.extend(answer.set.into_iter().map(|(key, value)| (key, Value::from_json(value)))),
            Err(DavError::HookRefused { status, .. }) => {
                let refused = match status {
                    403 => need_privileges(),
                    507 => dead_outcome(507),
                    status => (status, None),
                };
                for index in &plan.parent_ops {
                    outcomes[*index] = Some(refused.clone());
                }
                return Ok(answer(root, path, resource, &ops, outcomes));
            }
            Err(error) => return Err(error),
        }
    }
    let mut writes = Vec::new();
    if !parent_set.is_empty() {
        writes.push(DataOp::Update { collection: parent_collection, id: calendar.parent_id.clone(), set: parent_set, version: None });
    }
    if let (Some(id), Some(collection)) = (member_id, members_collection)
        && !plan.member.is_empty()
    {
        writes.push(DataOp::Update { collection, id, set: plan.member.clone(), version: None });
    }
    let now = state.clock.now_ms();
    let written = blocking(move || {
        Ok(data.batch_also(writes, move |tx| match dead_ops.is_empty() {
            true => Ok(Ok(Vec::new())),
            false => DeadProps::write_in(tx, &own, &key, &dead_ops, now),
        }))
    })
    .await?;
    match written {
        Ok(Ok(_)) => {}
        Ok(Err(statuses)) => {
            for ((_, status), index) in statuses.into_iter().zip(&dead_index) {
                outcomes[*index] = Some(dead_outcome(status));
            }
        }
        Err(error) => {
            let refused = refusal_of(error)?;
            for index in plan.parent_ops.iter().chain(&plan.member_ops) {
                outcomes[*index] = Some(refused.clone());
            }
        }
    }
    Ok(answer(root, path, resource, &ops, outcomes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The VTIMEZONE of a zone, and the zone of a VTIMEZONE: Europe/Berlin goes both ways; a zone that is not known has
    /// none.
    #[test]
    fn a_zone_goes_both_ways() {
        let text = timezone_text("Europe/Berlin").unwrap_or_default();
        for part in ["BEGIN:VCALENDAR", "BEGIN:VTIMEZONE", "TZID:Europe/Berlin", "END:VCALENDAR"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(zone_of(&text).as_deref(), Some("Europe/Berlin"));
        assert_eq!(timezone_text("Nowhere/Land"), None);
        assert_eq!(zone_of("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n"), None);
    }
}
