//! The typed `dav.calendars` entry and its check against the schema (spec 9.2, 9.6; plan dav-3, Task 3). The shape check
//! of the registry (`registries.rs`) made each named key a text of 1 to 64 bytes; this check reads the schema: each
//! collection exists and is owned by the entry's package, each column has its kind, the scope column leads an index,
//! `href` has a unique index on (parent, href), `uid` has an index on (parent, uid), and an enum `component` has each
//! component of the entry. A fault is `<key>: <reason>`, and the entry is left out of the generation.

use std::collections::BTreeMap;

use ferrobase_data::schema::Collection;
use ferrobase_data::{FieldType, PackageName, Row, Value};
use serde_json::Value as Json;

use crate::mapping::{CalendarEntry, FieldKind, FieldWant, Reader, USERS, first_fault, target, text_at};

/// A key of the index of a calendar object (spec 9.2). dav-4 adds the keys of a contact to an enum of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IndexKey {
    /// `uid`: the UID of the object.
    Uid,
    /// `component`: `VEVENT` or `VTODO`.
    Component,
    /// `summary`.
    Summary,
    /// `description`.
    Description,
    /// `location`.
    Location,
    /// `start`: the start of the first instance.
    Start,
    /// `end`: the end of the first instance.
    End,
    /// `allDay`.
    AllDay,
    /// `tz`: the zone of the start.
    Tz,
    /// `rrule`.
    Rrule,
    /// `recurrenceEnd`: the end of the last instance; null for a series with no end.
    RecurrenceEnd,
    /// `status`.
    Status,
    /// `due`.
    Due,
    /// `transp`.
    Transp,
    /// `organizer`.
    Organizer,
}

impl IndexKey {
    /// Each key, in the order of spec 9.2.
    pub const ALL: [IndexKey; 15] = [
        IndexKey::Uid,
        IndexKey::Component,
        IndexKey::Summary,
        IndexKey::Description,
        IndexKey::Location,
        IndexKey::Start,
        IndexKey::End,
        IndexKey::AllDay,
        IndexKey::Tz,
        IndexKey::Rrule,
        IndexKey::RecurrenceEnd,
        IndexKey::Status,
        IndexKey::Due,
        IndexKey::Transp,
        IndexKey::Organizer,
    ];

    /// The spec's key of each variant (`uid`, `allDay`, `recurrenceEnd`, …): the key of `IndexValues` and of the mark
    /// (ruling 6).
    #[must_use]
    pub fn spec_key(self) -> &'static str {
        match self {
            IndexKey::Uid => "uid",
            IndexKey::Component => "component",
            IndexKey::Summary => "summary",
            IndexKey::Description => "description",
            IndexKey::Location => "location",
            IndexKey::Start => "start",
            IndexKey::End => "end",
            IndexKey::AllDay => "allDay",
            IndexKey::Tz => "tz",
            IndexKey::Rrule => "rrule",
            IndexKey::RecurrenceEnd => "recurrenceEnd",
            IndexKey::Status => "status",
            IndexKey::Due => "due",
            IndexKey::Transp => "transp",
            IndexKey::Organizer => "organizer",
        }
    }

    /// True for a key that the entry must map (spec 9.2).
    fn required(self) -> bool {
        matches!(self, IndexKey::Uid | IndexKey::Component | IndexKey::Start | IndexKey::End | IndexKey::AllDay | IndexKey::RecurrenceEnd)
    }

    /// The kinds that the column of the key can have (spec 9.2).
    fn kinds(self) -> &'static [FieldKind] {
        match self {
            IndexKey::Component => &[FieldKind::TextOrEnum],
            IndexKey::Start | IndexKey::End | IndexKey::RecurrenceEnd | IndexKey::Due => &[FieldKind::Date],
            IndexKey::AllDay => &[FieldKind::Bool],
            _ => &[FieldKind::Text],
        }
    }

    /// The key of the entry check: `index.<spec key>`.
    fn want_key(self) -> &'static str {
        match self {
            IndexKey::Uid => "index.uid",
            IndexKey::Component => "index.component",
            IndexKey::Summary => "index.summary",
            IndexKey::Description => "index.description",
            IndexKey::Location => "index.location",
            IndexKey::Start => "index.start",
            IndexKey::End => "index.end",
            IndexKey::AllDay => "index.allDay",
            IndexKey::Tz => "index.tz",
            IndexKey::Rrule => "index.rrule",
            IndexKey::RecurrenceEnd => "index.recurrenceEnd",
            IndexKey::Status => "index.status",
            IndexKey::Due => "index.due",
            IndexKey::Transp => "index.transp",
            IndexKey::Organizer => "index.organizer",
        }
    }
}

/// The parent of a calendar entry: the collection of the calendars and its columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentMap {
    /// The address of the collection of the calendars.
    pub collection: String,
    /// The relation to the owner (`users`).
    pub owner: String,
    /// The members of a calendar, which put it in the home of each member.
    pub members: Option<ParentMembers>,
    /// The text column of `displayname`.
    pub name: Option<String>,
    /// The text column of `calendar-description`.
    pub description: Option<String>,
    /// The text column of `calendar-color`.
    pub color: Option<String>,
    /// The text column of the zone (`calendar-timezone`): an IANA zone name.
    pub timezone: Option<String>,
    /// The column of `calendar-order` (an integer or a text).
    pub order: Option<String>,
    /// The date column of a soft delete.
    pub deleted_at: Option<String>,
}

/// The members collection of a calendar entry: a row names a calendar and a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentMembers {
    /// The address of the collection.
    pub collection: String,
    /// The relation to the calendar.
    pub parent: String,
    /// The relation to the user.
    pub user: String,
    /// The text column of the member's own color.
    pub color: Option<String>,
}

/// The objects collection of an entry: the columns of the raw text, the mark, the href and the index (`K`: the key of
/// the index, [`IndexKey`] for a calendar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMap<K> {
    /// The address of the collection.
    pub collection: String,
    /// The relation to the parent: the scope column.
    pub parent: String,
    /// The text column of the raw text.
    pub raw: String,
    /// The text column of the index mark (spec 16.3).
    pub mark: String,
    /// The text column of the resource name.
    pub href: String,
    /// The date column of a soft delete.
    pub deleted_at: Option<String>,
    /// The date column of the last change (dav-2 ruling 22).
    pub modified: Option<String>,
    /// The column of each mapped index key.
    pub index: BTreeMap<K, String>,
}

/// The typed entry. It keeps the raw entry (`raw`), which `hooks::mapped_columns` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarEntryTyped {
    /// The name of the entry: a segment of its paths.
    pub name: String,
    /// The package that gave the entry and that owns its collections.
    pub package: PackageName,
    /// The calendars.
    pub parent: ParentMap,
    /// The events and the tasks.
    pub objects: ObjectMap<IndexKey>,
    /// The components that the entry serves: `VEVENT`, `VTODO` or both.
    pub components: Vec<String>,
    /// The aliases of the entry.
    pub aliases: Vec<String>,
    /// True when a calendar of the entry can be the default calendar of its owner (spec 14.1).
    pub scheduling_default: bool,
    /// The entry as the package gave it.
    pub raw: CalendarEntry,
}

impl CalendarEntryTyped {
    /// True when `row` of the parent collection is not soft-deleted.
    #[must_use]
    pub fn parent_is_live(&self, row: &Row) -> bool {
        self.parent.deleted_at.as_ref().is_none_or(|column| matches!(row.get(column), None | Some(Value::Null)))
    }

    /// The columns of the parent collection that `dav` writes: a hook cannot set them (spec 9.5).
    #[must_use]
    pub fn parent_columns(&self) -> std::collections::BTreeSet<String> {
        let parent = &self.parent;
        let mut columns: std::collections::BTreeSet<String> = ["id".to_string(), parent.owner.clone()].into_iter().collect();
        for column in [&parent.name, &parent.description, &parent.color, &parent.timezone, &parent.order, &parent.deleted_at] {
            columns.extend(column.iter().cloned());
        }
        columns
    }

    /// The row of the privilege probe (ruling 10): a new object in the calendar `parent` with the mapped required
    /// columns only.
    #[must_use]
    pub fn probe_row(&self, parent: &str) -> Row {
        let objects = &self.objects;
        let mut row = Row::from([
            (objects.parent.clone(), Value::Text(parent.to_string())),
            (objects.raw.clone(), Value::Text(String::new())),
            (objects.mark.clone(), Value::Text(String::new())),
            (objects.href.clone(), Value::Text("x.ics".to_string())),
        ]);
        let probe = [
            (IndexKey::Uid, Value::Text("x".to_string())),
            (IndexKey::Component, Value::Text("VEVENT".to_string())),
            (IndexKey::Start, Value::Int(0)),
            (IndexKey::End, Value::Int(0)),
            (IndexKey::AllDay, Value::Bool(false)),
            (IndexKey::RecurrenceEnd, Value::Null),
        ];
        for (key, value) in probe {
            if let Some(column) = objects.index.get(&key) {
                row.insert(column.clone(), value);
            }
        }
        row
    }
}

/// The columns that a calendar entry names, before the check of the schema. The shape check of the registry made each
/// required key a text, so a missing key here is a fault of that check.
fn parse(entry: &CalendarEntry) -> Result<CalendarEntryTyped, (String, String)> {
    let value = &entry.raw;
    let at = |path: &[&str]| text_at(value, path);
    let need = |key: &str, path: &[&str]| at(path).ok_or_else(|| (key.to_string(), "is missing".to_string()));
    let members = match value.get("parent").and_then(|parent| parent.get("members")) {
        None => None,
        Some(_) => Some(ParentMembers {
            collection: need("members.collection", &["parent", "members", "collection"])?,
            parent: need("members.parent", &["parent", "members", "parent"])?,
            user: need("members.user", &["parent", "members", "user"])?,
            color: at(&["parent", "members", "color"]),
        }),
    };
    let parent = ParentMap {
        collection: need("parent.collection", &["parent", "collection"])?,
        owner: need("parent.owner", &["parent", "owner"])?,
        members,
        name: at(&["parent", "name"]),
        description: at(&["parent", "description"]),
        color: at(&["parent", "color"]),
        timezone: at(&["parent", "timezone"]),
        order: at(&["parent", "order"]),
        deleted_at: at(&["parent", "deletedAt"]),
    };
    let mut index = BTreeMap::new();
    for key in IndexKey::ALL {
        if let Some(column) = at(&["objects", "index", key.spec_key()]) {
            index.insert(key, column);
        }
    }
    let objects = ObjectMap {
        collection: need("objects.collection", &["objects", "collection"])?,
        parent: need("objects.parent", &["objects", "parent"])?,
        raw: need("objects.raw", &["objects", "raw"])?,
        mark: need("objects.mark", &["objects", "mark"])?,
        href: need("objects.href", &["objects", "href"])?,
        deleted_at: at(&["objects", "deletedAt"]),
        modified: at(&["objects", "modified"]),
        index,
    };
    let texts = |key: &str| -> Vec<String> {
        value.get(key).and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).map(str::to_string).collect()
    };
    Ok(CalendarEntryTyped {
        name: entry.name.clone(),
        package: entry.package.clone(),
        parent,
        objects,
        components: texts("components"),
        aliases: texts("aliases"),
        scheduling_default: value.get("schedulingDefault").and_then(Json::as_bool).unwrap_or(false),
        raw: entry.clone(),
    })
}

pub(crate) const fn want(key: &'static str, kinds: &'static [FieldKind], required: bool) -> FieldWant {
    FieldWant { key, kinds, required }
}

pub(crate) const RELATION: &[FieldKind] = &[FieldKind::Relation];
pub(crate) const TEXT: &[FieldKind] = &[FieldKind::Text];
pub(crate) const DATE: &[FieldKind] = &[FieldKind::Date];
const ORDER: &[FieldKind] = &[FieldKind::Int, FieldKind::Text];

/// The first fault of the parent collection `def` of `entry`: the kind of each column, and `owner` a relation to `users`.
fn parent_fault(def: &Collection, entry: &CalendarEntryTyped) -> Option<(&'static str, String)> {
    let parent = &entry.parent;
    // The first item is the scope of `first_fault`; the parent collection has no scope column, so the owner (a relation
    // that the home reads by user) is the first item, and it leads an index.
    let wants = [
        (want("parent.owner", RELATION, true), Some(parent.owner.as_str())),
        (want("parent.name", TEXT, false), parent.name.as_deref()),
        (want("parent.description", TEXT, false), parent.description.as_deref()),
        (want("parent.color", TEXT, false), parent.color.as_deref()),
        (want("parent.timezone", TEXT, false), parent.timezone.as_deref()),
        (want("parent.order", ORDER, false), parent.order.as_deref()),
        (want("parent.deletedAt", DATE, false), parent.deleted_at.as_deref()),
    ];
    if let Some(fault) = first_fault(def, &wants) {
        return Some(fault);
    }
    if target(def, &parent.owner).as_deref() != Some(USERS) {
        return Some(("parent.owner", format!("names the field {}, which is not a relation to {USERS}", parent.owner)));
    }
    None
}

/// The first fault of the members collection `def`: `user` a relation to `users` that leads an index (the home reads the
/// members of one user), `parent` a relation to the parent collection, `color` a text.
pub(crate) fn members_fault(def: &Collection, parent: &str, members: &ParentMembers) -> Option<(&'static str, String)> {
    let wants = [
        (want("members.user", RELATION, true), Some(members.user.as_str())),
        (want("members.parent", RELATION, true), Some(members.parent.as_str())),
        (want("members.color", TEXT, false), members.color.as_deref()),
    ];
    if let Some(fault) = first_fault(def, &wants) {
        return Some(fault);
    }
    if target(def, &members.parent).as_deref() != Some(parent) {
        return Some(("members.parent", format!("names the field {}, which is not a relation to {parent}", members.parent)));
    }
    if target(def, &members.user).as_deref() != Some(USERS) {
        return Some(("members.user", format!("names the field {}, which is not a relation to {USERS}", members.user)));
    }
    None
}

/// True when `def` has an index whose fields are `fields` in their order, or (with `unique`) a unique index of these
/// fields in any order.
pub(crate) fn has_index(def: &Collection, fields: [&str; 2], unique: bool) -> bool {
    def.indexes.iter().any(|index| {
        let leads = index.fields.len() >= 2 && index.fields[0] == fields[0] && index.fields[1] == fields[1];
        let same = index.fields.len() == 2 && fields.iter().all(|field| index.fields.iter().any(|own| own == field));
        if unique { index.unique && same } else { leads }
    })
}

/// The first fault of the objects collection `def` (spec 9.6): each column has its kind, `parent` leads an index and is a
/// relation to the parent collection, `href` has a unique index on (parent, href), `uid` has an index on (parent, uid),
/// and an enum `component` has each component of the entry.
fn objects_fault(def: &Collection, entry: &CalendarEntryTyped) -> Option<(&'static str, String)> {
    let objects = &entry.objects;
    let mut wants = vec![
        (want("objects.parent", RELATION, true), Some(objects.parent.as_str())),
        (want("objects.raw", TEXT, true), Some(objects.raw.as_str())),
        (want("objects.mark", TEXT, true), Some(objects.mark.as_str())),
        (want("objects.href", TEXT, true), Some(objects.href.as_str())),
        (want("objects.deletedAt", DATE, false), objects.deleted_at.as_deref()),
        (want("objects.modified", DATE, false), objects.modified.as_deref()),
    ];
    for key in IndexKey::ALL {
        wants.push((want(key.want_key(), key.kinds(), key.required()), objects.index.get(&key).map(String::as_str)));
    }
    if let Some(fault) = first_fault(def, &wants) {
        return Some(fault);
    }
    if target(def, &objects.parent).as_deref() != Some(entry.parent.collection.as_str()) {
        let reason = format!("names the field {}, which is not a relation to {}", objects.parent, entry.parent.collection);
        return Some(("objects.parent", reason));
    }
    if !has_index(def, [&objects.parent, &objects.href], true) {
        return Some(("objects.href", format!("has no unique index on ({}, {})", objects.parent, objects.href)));
    }
    let uid = objects.index.get(&IndexKey::Uid).map_or("", String::as_str);
    if !has_index(def, [&objects.parent, uid], false) {
        return Some(("index.uid", format!("has no index on ({}, {uid})", objects.parent)));
    }
    let component = objects.index.get(&IndexKey::Component).map_or("", String::as_str);
    if let Some(FieldType::Enum(variants)) = def.fields.get(component).map(|field| &field.field_type)
        && let Some(missing) = entry.components.iter().find(|name| !variants.contains(name))
    {
        return Some(("index.component", format!("names the enum field {component}, which has no variant {missing}")));
    }
    None
}

/// The first fault of the three definitions of `entry` (`members` with the members collection, when the entry has one).
fn schema_fault(
    parent: &Collection,
    members: Option<&Collection>,
    objects: &Collection,
    entry: &CalendarEntryTyped,
) -> Option<(&'static str, String)> {
    if let Some(fault) = parent_fault(parent, entry) {
        return Some(fault);
    }
    if let (Some(def), Some(map)) = (members, &entry.parent.members)
        && let Some(fault) = members_fault(def, &entry.parent.collection, map)
    {
        return Some(fault);
    }
    objects_fault(objects, entry)
}

/// Spec 9.2 and 9.6 for a calendar entry: the wants of each field, then `check_fields` of dav-2, then the index and
/// variant checks. The fault is `<key>: <reason>`.
pub(crate) fn check_calendar_entry(entry: &CalendarEntry, reader: &Reader<'_>) -> Result<CalendarEntryTyped, String> {
    let fault = |(key, reason): (String, String)| format!("{key}: {reason}");
    let typed = parse(entry).map_err(fault)?;
    let owned =
        |key: &str, address: &str| reader.owned_collection(address, &typed.package).map_err(|reason| fault((key.to_string(), reason)));
    let parent = owned("parent.collection", &typed.parent.collection)?;
    let members = match &typed.parent.members {
        Some(members) => Some(owned("members.collection", &members.collection)?),
        None => None,
    };
    let objects = owned("objects.collection", &typed.objects.collection)?;
    match schema_fault(&parent, members.as_ref(), &objects, &typed) {
        Some((key, reason)) => Err(fault((key.to_string(), reason))),
        None => Ok(typed),
    }
}

/// Each want of the entry check (S30), each with its twin: the entry of the example passes.
#[cfg(test)]
mod tests {
    use super::*;
    use ferrobase_data::{CollectionName, Field, Index, OnDelete, Rules};

    fn field(field_type: FieldType) -> Field {
        Field { field_type, required: false, default: None, read: None, write: None }
    }

    fn relation(target: &str) -> FieldType {
        FieldType::Relation { target: CollectionName::parse(target).unwrap(), on_delete: OnDelete::Cascade }
    }

    fn def(fields: &[(&str, FieldType)], indexes: &[(&[&str], bool)]) -> Collection {
        Collection {
            fields: fields.iter().map(|(name, field_type)| ((*name).to_string(), field(field_type.clone()))).collect(),
            indexes: indexes
                .iter()
                .map(|(fields, unique)| Index { fields: fields.iter().map(|f| (*f).to_string()).collect(), unique: *unique })
                .collect(),
            rules: Rules::default(),
            search: None,
        }
    }

    fn calendars() -> Collection {
        def(
            &[
                ("owner", relation("users")),
                ("name", FieldType::Text),
                ("description", FieldType::Text),
                ("color", FieldType::Text),
                ("timezone", FieldType::Text),
                ("sort", FieldType::Int),
                ("deleted_at", FieldType::Date),
            ],
            &[(&["owner"], false)],
        )
    }

    fn members() -> Collection {
        def(
            &[("calendar", relation("calendar/calendars")), ("user", relation("users")), ("color", FieldType::Text)],
            &[(&["calendar", "user"], true), (&["user"], false)],
        )
    }

    fn event_fields() -> Vec<(&'static str, FieldType)> {
        vec![
            ("calendar", relation("calendar/calendars")),
            ("ics", FieldType::Text),
            ("ics_mark", FieldType::Text),
            ("dav_name", FieldType::Text),
            ("ical_uid", FieldType::Text),
            ("kind", FieldType::Enum(vec!["VEVENT".to_string(), "VTODO".to_string()])),
            ("title", FieldType::Text),
            ("description", FieldType::Text),
            ("location", FieldType::Text),
            ("start", FieldType::Date),
            ("ends", FieldType::Date),
            ("all_day", FieldType::Bool),
            ("timezone", FieldType::Text),
            ("recurrence", FieldType::Text),
            ("recurrence_end", FieldType::Date),
            ("status", FieldType::Text),
            ("due", FieldType::Date),
            ("busy_status", FieldType::Text),
            ("organizer_email", FieldType::Text),
            ("updated", FieldType::Date),
            ("deleted_at", FieldType::Date),
        ]
    }

    const EVENT_INDEXES: [(&[&str], bool); 3] =
        [(&["calendar", "start"], false), (&["calendar", "dav_name"], true), (&["calendar", "ical_uid"], false)];

    fn events_with(change: (&'static str, FieldType)) -> Collection {
        let mut fields = event_fields();
        for item in &mut fields {
            if item.0 == change.0 {
                item.1 = change.1.clone();
            }
        }
        def(&fields, &EVENT_INDEXES)
    }

    /// The entry of `example/packages/calendar/server/index.ts`.
    fn entry() -> CalendarEntryTyped {
        let raw = CalendarEntry {
            name: "calendar".to_string(),
            package: PackageName::parse("calendar").unwrap(),
            raw: serde_json::json!({
                "name": "calendar", "aliases": ["/calendar"], "schedulingDefault": true,
                "parent": {
                    "collection": "calendar/calendars", "owner": "owner",
                    "members": { "collection": "calendar/members", "parent": "calendar", "user": "user", "color": "color" },
                    "name": "name", "description": "description", "color": "color", "timezone": "timezone", "order": "sort",
                    "deletedAt": "deleted_at",
                },
                "objects": {
                    "collection": "calendar/events", "parent": "calendar", "raw": "ics", "mark": "ics_mark", "href": "dav_name",
                    "deletedAt": "deleted_at", "modified": "updated",
                    "index": {
                        "uid": "ical_uid", "component": "kind", "summary": "title", "description": "description",
                        "location": "location", "start": "start", "end": "ends", "allDay": "all_day", "tz": "timezone",
                        "rrule": "recurrence", "recurrenceEnd": "recurrence_end", "status": "status", "due": "due",
                        "transp": "busy_status", "organizer": "organizer_email",
                    },
                },
                "components": ["VEVENT", "VTODO"],
            }),
        };
        parse(&raw).unwrap()
    }

    fn key_of(fault: Option<(&'static str, String)>) -> Option<&'static str> {
        fault.map(|(key, _)| key)
    }

    #[test]
    fn the_example_entry_passes_and_is_typed() {
        let entry = entry();
        assert_eq!(schema_fault(&calendars(), Some(&members()), &events_with(("title", FieldType::Text)), &entry), None);
        assert_eq!(entry.objects.index.len(), 15);
        assert_eq!(entry.objects.index.get(&IndexKey::End).map(String::as_str), Some("ends"));
        assert_eq!(entry.parent.members.as_ref().and_then(|members| members.color.as_deref()), Some("color"));
        assert!(entry.scheduling_default);
        assert_eq!(entry.components, ["VEVENT", "VTODO"]);
        let keys: Vec<&str> = IndexKey::ALL.iter().map(|key| key.spec_key()).collect();
        assert_eq!(keys.len(), keys.iter().collect::<std::collections::BTreeSet<_>>().len(), "each spec key once");
    }

    /// Each index key needs its kind: `start` to a text is the fault of K5.
    #[test]
    fn each_index_column_needs_its_kind() {
        let entry = entry();
        let cases = [
            ("start", FieldType::Text, "index.start"),
            ("ends", FieldType::Text, "index.end"),
            ("recurrence_end", FieldType::Text, "index.recurrenceEnd"),
            ("due", FieldType::Text, "index.due"),
            ("all_day", FieldType::Text, "index.allDay"),
            ("kind", FieldType::Bool, "index.component"),
            ("ical_uid", FieldType::Int, "index.uid"),
            ("title", FieldType::Date, "index.summary"),
            ("busy_status", FieldType::Bool, "index.transp"),
            ("ics", FieldType::Bool, "objects.raw"),
            ("ics_mark", FieldType::Int, "objects.mark"),
            ("dav_name", FieldType::Bool, "objects.href"),
            ("updated", FieldType::Text, "objects.modified"),
            ("deleted_at", FieldType::Text, "objects.deletedAt"),
            ("calendar", FieldType::Text, "objects.parent"),
            ("calendar", relation("users"), "objects.parent"),
        ];
        for (column, field_type, key) in cases {
            assert_eq!(key_of(objects_fault(&events_with((column, field_type.clone())), &entry)), Some(key), "{column}: {field_type:?}");
        }
        assert_eq!(key_of(objects_fault(&events_with(("kind", FieldType::Text)), &entry)), None, "component may be a text");
    }

    /// A required key that the entry does not map is a fault; an optional one is not.
    #[test]
    fn a_missing_required_key_is_a_fault() {
        let mut entry = entry();
        entry.objects.index.remove(&IndexKey::Summary);
        assert_eq!(objects_fault(&events_with(("title", FieldType::Text)), &entry), None, "summary is optional");
        entry.objects.index.remove(&IndexKey::RecurrenceEnd);
        assert_eq!(key_of(objects_fault(&events_with(("title", FieldType::Text)), &entry)), Some("index.recurrenceEnd"));
    }

    /// The indexes of spec 9.6: (parent, href) unique, (parent, uid), and the scope column leads an index.
    #[test]
    fn the_indexes_are_checked() {
        let entry = entry();
        let with = |indexes: &[(&[&str], bool)]| def(&event_fields(), indexes);
        assert_eq!(objects_fault(&with(&EVENT_INDEXES), &entry), None, "the twin");
        let no_unique = with(&[(&["calendar", "start"], false), (&["calendar", "dav_name"], false), (&["calendar", "ical_uid"], false)]);
        assert_eq!(key_of(objects_fault(&no_unique, &entry)), Some("objects.href"));
        let no_uid = with(&[(&["calendar", "dav_name"], true)]);
        assert_eq!(key_of(objects_fault(&no_uid, &entry)), Some("index.uid"));
        let uid_second = with(&[(&["calendar", "dav_name"], true), (&["ical_uid", "calendar"], false)]);
        assert_eq!(key_of(objects_fault(&uid_second, &entry)), Some("index.uid"));
        let no_scope = with(&[(&["dav_name", "calendar"], true), (&["ical_uid"], false)]);
        assert_eq!(key_of(objects_fault(&no_scope, &entry)), Some("objects.parent"));
        let unique_any_order = with(&[(&["dav_name", "calendar"], true), (&["calendar", "ical_uid"], false)]);
        assert_eq!(objects_fault(&unique_any_order, &entry), None, "a unique index of (href, parent) holds too");
    }

    /// An enum `component` must have each component of the entry; a text column passes.
    #[test]
    fn an_enum_component_needs_each_component() {
        let entry = entry();
        let enum_of = |variants: &[&str]| FieldType::Enum(variants.iter().map(|variant| (*variant).to_string()).collect());
        let fault = objects_fault(&events_with(("kind", enum_of(&["VEVENT"]))), &entry);
        assert!(fault.as_ref().is_some_and(|(key, reason)| *key == "index.component" && reason.contains("VTODO")), "{fault:?}");
        assert_eq!(objects_fault(&events_with(("kind", enum_of(&["VTODO", "VEVENT", "VJOURNAL"]))), &entry), None);
        let mut events_only = entry.clone();
        events_only.components = vec!["VEVENT".to_string()];
        assert_eq!(objects_fault(&events_with(("kind", enum_of(&["VEVENT"]))), &events_only), None);
    }

    /// The parent and the members columns need their kinds and targets.
    #[test]
    fn the_parent_and_the_members_are_checked() {
        let entry = entry();
        let parent_with = |column: &str, field_type: FieldType| {
            let mut def = calendars();
            def.fields.insert(column.to_string(), field(field_type));
            def
        };
        let cases = [
            ("owner", FieldType::Text, "parent.owner"),
            ("owner", relation("calendar/calendars"), "parent.owner"),
            ("name", FieldType::Int, "parent.name"),
            ("color", FieldType::Bool, "parent.color"),
            ("timezone", FieldType::Int, "parent.timezone"),
            ("sort", FieldType::Bool, "parent.order"),
            ("deleted_at", FieldType::Text, "parent.deletedAt"),
        ];
        for (column, field_type, key) in cases {
            assert_eq!(key_of(parent_fault(&parent_with(column, field_type.clone()), &entry)), Some(key), "{column}: {field_type:?}");
        }
        assert_eq!(parent_fault(&parent_with("sort", FieldType::Text), &entry), None, "order may be a text");
        let members_map = entry.parent.members.clone().unwrap();
        assert_eq!(members_fault(&members(), "calendar/calendars", &members_map), None, "the twin");
        let members_with = |column: &str, field_type: FieldType, indexes: &[(&[&str], bool)]| {
            let mut def = members();
            def.fields.insert(column.to_string(), field(field_type));
            def.indexes = def_indexes(indexes);
            def
        };
        let both: &[(&[&str], bool)] = &[(&["calendar", "user"], true), (&["user"], false)];
        let cases = [
            (members_with("user", FieldType::Text, both), "members.user"),
            (members_with("user", relation("calendar/calendars"), both), "members.user"),
            (members_with("calendar", relation("users"), both), "members.parent"),
            (members_with("color", FieldType::Int, both), "members.color"),
            (members_with("user", relation("users"), &[(&["calendar", "user"], true)]), "members.user"),
        ];
        for (index, (def, key)) in cases.iter().enumerate() {
            assert_eq!(key_of(members_fault(def, "calendar/calendars", &members_map)), Some(*key), "case {index}");
        }
    }

    fn def_indexes(indexes: &[(&[&str], bool)]) -> Vec<Index> {
        indexes
            .iter()
            .map(|(fields, unique)| Index { fields: fields.iter().map(|f| (*f).to_string()).collect(), unique: *unique })
            .collect()
    }

    /// Ruling 10: the probe row has the mapped required columns only, with the entry's column names.
    #[test]
    fn the_probe_row_has_the_required_columns() {
        let row = entry().probe_row("P");
        let keys: Vec<&str> = row.keys().map(String::as_str).collect();
        assert_eq!(keys, ["all_day", "calendar", "dav_name", "ends", "ical_uid", "ics", "ics_mark", "kind", "recurrence_end", "start"]);
        assert_eq!(row.get("calendar"), Some(&Value::Text("P".to_string())));
        assert_eq!(row.get("recurrence_end"), Some(&Value::Null));
    }
}
