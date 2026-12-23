//! The typed `dav.addressbooks` entry and its check against the schema (spec 9.3, 9.6; plan dav-4, Task 2, ruling 2).
//! The shape check of the registry (`registries.rs`) made each named key a text of 1 to 64 bytes; this check reads the
//! schema: each collection exists and is owned by the entry's package, each column has its kind, the scope column leads
//! an index, `href` has a unique index on (parent, href), `uid` has an index on (parent, uid), an enum `kind` has the
//! variants `individual` and `group`, and `versions` is a non-empty subset of `3.0` and `4.0`. A fault is
//! `<key>: <reason>`, and the entry is left out of the generation.

use std::collections::{BTreeMap, BTreeSet};

use calcard::vcard::VCardVersion;
use ferrobase_data::schema::Collection;
use ferrobase_data::{FieldType, PackageName, Row, Value};
use serde_json::Value as Json;

use crate::caldav::entry::{DATE, ObjectMap, ParentMap, ParentMembers, RELATION, TEXT, has_index, members_fault, want};
use crate::mapping::{BookEntry, FieldKind, Reader, USERS, first_fault, target, text_at};

/// A key of the index of a card (spec 9.3; ruling 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CardKey {
    /// `uid`: the UID of the card.
    Uid,
    /// `fullName`: FN.
    FullName,
    /// `givenName`: the second part of N.
    GivenName,
    /// `familyName`: the first part of N.
    FamilyName,
    /// `email`: the preferred EMAIL, else the first.
    Email,
    /// `phone`: the preferred TEL, else the first.
    Phone,
    /// `org`: the first part of ORG.
    Org,
    /// `title`: TITLE.
    Title,
    /// `note`: NOTE.
    Note,
    /// `kind`: `individual` or `group`.
    Kind,
}

impl CardKey {
    /// Each key, in the order of spec 9.3.
    pub const ALL: [CardKey; 10] = [
        CardKey::Uid,
        CardKey::FullName,
        CardKey::GivenName,
        CardKey::FamilyName,
        CardKey::Email,
        CardKey::Phone,
        CardKey::Org,
        CardKey::Title,
        CardKey::Note,
        CardKey::Kind,
    ];

    /// The spec's key name (`fullName`, …), used in the mark (as `IndexKey::spec_key`).
    #[must_use]
    pub fn spec_key(self) -> &'static str {
        match self {
            CardKey::Uid => "uid",
            CardKey::FullName => "fullName",
            CardKey::GivenName => "givenName",
            CardKey::FamilyName => "familyName",
            CardKey::Email => "email",
            CardKey::Phone => "phone",
            CardKey::Org => "org",
            CardKey::Title => "title",
            CardKey::Note => "note",
            CardKey::Kind => "kind",
        }
    }

    /// True for a key that the entry must map (spec 9.3: `uid` is required).
    fn required(self) -> bool {
        self == CardKey::Uid
    }

    /// The kinds that the column of the key can have: `kind` a text or an enum, each other key a text.
    fn kinds(self) -> &'static [FieldKind] {
        match self {
            CardKey::Kind => &[FieldKind::TextOrEnum],
            _ => &[FieldKind::Text],
        }
    }

    /// The key of the entry check: `index.<spec key>`.
    fn want_key(self) -> &'static str {
        match self {
            CardKey::Uid => "index.uid",
            CardKey::FullName => "index.fullName",
            CardKey::GivenName => "index.givenName",
            CardKey::FamilyName => "index.familyName",
            CardKey::Email => "index.email",
            CardKey::Phone => "index.phone",
            CardKey::Org => "index.org",
            CardKey::Title => "index.title",
            CardKey::Note => "index.note",
            CardKey::Kind => "index.kind",
        }
    }
}

/// The variants that an enum `kind` column must have.
const KINDS: [&str; 2] = ["individual", "group"];

/// The text of a vCard version in `supported-address-data` and in the entry.
#[must_use]
pub fn version_text(version: VCardVersion) -> &'static str {
    match version {
        VCardVersion::V2_0 => "2.0",
        VCardVersion::V2_1 => "2.1",
        VCardVersion::V3_0 => "3.0",
        VCardVersion::V4_0 => "4.0",
    }
}

/// The typed entry. It keeps the raw entry (`raw`), which `hooks::mapped_columns` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct BookEntryTyped {
    /// The name of the entry: a segment of its paths.
    pub name: String,
    /// The package that gave the entry and that owns its collections.
    pub package: PackageName,
    /// The address books. A book has no color, zone or order: those columns are `None`.
    pub parent: ParentMap,
    /// The cards.
    pub objects: ObjectMap<CardKey>,
    /// The vCard versions that the entry serves; the first is the version of a built card (ruling 7). Default `4.0`.
    pub versions: Vec<VCardVersion>,
    /// The aliases of the entry.
    pub aliases: Vec<String>,
    /// The entry as the package gave it.
    pub raw: BookEntry,
}

impl BookEntryTyped {
    /// True when `row` of the parent collection is not soft-deleted.
    #[must_use]
    pub fn parent_is_live(&self, row: &Row) -> bool {
        self.parent.deleted_at.as_ref().is_none_or(|column| matches!(row.get(column), None | Some(Value::Null)))
    }

    /// The columns of the parent collection that `dav` writes: a hook cannot set them (spec 9.5).
    #[must_use]
    pub fn parent_columns(&self) -> BTreeSet<String> {
        let parent = &self.parent;
        let mut columns: BTreeSet<String> = ["id".to_string(), parent.owner.clone()].into_iter().collect();
        for column in [&parent.name, &parent.description, &parent.deleted_at] {
            columns.extend(column.iter().cloned());
        }
        columns
    }

    /// The row of the privilege probe (dav-3 ruling 10): a new card in the book `parent` with the mapped required columns
    /// and `kind` only.
    #[must_use]
    pub fn probe_row(&self, parent: &str) -> Row {
        let objects = &self.objects;
        let mut row = Row::from([
            (objects.parent.clone(), Value::Text(parent.to_string())),
            (objects.raw.clone(), Value::Text(String::new())),
            (objects.mark.clone(), Value::Text(String::new())),
            (objects.href.clone(), Value::Text("x.vcf".to_string())),
        ]);
        let probe = [(CardKey::Uid, Value::Text("x".to_string())), (CardKey::Kind, Value::Text("individual".to_string()))];
        for (key, value) in probe {
            if let Some(column) = objects.index.get(&key) {
                row.insert(column.clone(), value);
            }
        }
        row
    }
}

/// The versions of the entry: `["4.0"]` with no `versions` key; else each value once, `3.0` or `4.0`, at least one.
fn versions_of(value: &Json) -> Result<Vec<VCardVersion>, (String, String)> {
    let fault = |reason: &str| ("versions".to_string(), reason.to_string());
    let Some(items) = value.get("versions") else { return Ok(vec![VCardVersion::V4_0]) };
    let items = items.as_array().ok_or_else(|| fault("is not a list"))?;
    let mut versions = Vec::with_capacity(items.len());
    for item in items {
        let version = match item.as_str() {
            Some("3.0") => VCardVersion::V3_0,
            Some("4.0") => VCardVersion::V4_0,
            _ => return Err(fault("has a value that is not 3.0 or 4.0")),
        };
        if versions.contains(&version) {
            return Err(fault("has a version two times"));
        }
        versions.push(version);
    }
    if versions.is_empty() {
        return Err(fault("is empty"));
    }
    Ok(versions)
}

/// The columns that an address-book entry names, before the check of the schema. The shape check of the registry made
/// each required key a text, so a missing key here is a fault of that check.
fn parse(entry: &BookEntry) -> Result<BookEntryTyped, (String, String)> {
    let value = &entry.raw;
    let at = |path: &[&str]| text_at(value, path);
    let need = |key: &str, path: &[&str]| at(path).ok_or_else(|| (key.to_string(), "is missing".to_string()));
    let members = match value.get("parent").and_then(|parent| parent.get("members")) {
        None => None,
        Some(_) => Some(ParentMembers {
            collection: need("members.collection", &["parent", "members", "collection"])?,
            parent: need("members.parent", &["parent", "members", "parent"])?,
            user: need("members.user", &["parent", "members", "user"])?,
            color: None,
        }),
    };
    let parent = ParentMap {
        collection: need("parent.collection", &["parent", "collection"])?,
        owner: need("parent.owner", &["parent", "owner"])?,
        members,
        name: at(&["parent", "name"]),
        description: at(&["parent", "description"]),
        color: None,
        timezone: None,
        order: None,
        deleted_at: at(&["parent", "deletedAt"]),
    };
    let mut index = BTreeMap::new();
    for key in CardKey::ALL {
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
    let aliases =
        value.get("aliases").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).map(str::to_string).collect();
    Ok(BookEntryTyped {
        name: entry.name.clone(),
        package: entry.package.clone(),
        parent,
        objects,
        versions: versions_of(value)?,
        aliases,
        raw: entry.clone(),
    })
}

/// The first fault of the parent collection `def` of `entry`: the kind of each column, and `owner` a relation to `users`.
fn parent_fault(def: &Collection, entry: &BookEntryTyped) -> Option<(&'static str, String)> {
    let parent = &entry.parent;
    // The first item is the scope of `first_fault`; the parent collection has no scope column, so the owner (a relation
    // that the home reads by user) is the first item, and it leads an index.
    let wants = [
        (want("parent.owner", RELATION, true), Some(parent.owner.as_str())),
        (want("parent.name", TEXT, false), parent.name.as_deref()),
        (want("parent.description", TEXT, false), parent.description.as_deref()),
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

/// The first fault of the objects collection `def` (spec 9.6): each column has its kind, `parent` leads an index and is a
/// relation to the parent collection, `href` has a unique index on (parent, href), `uid` has an index on (parent, uid),
/// and an enum `kind` has the variants `individual` and `group`.
fn objects_fault(def: &Collection, entry: &BookEntryTyped) -> Option<(&'static str, String)> {
    let objects = &entry.objects;
    let mut wants = vec![
        (want("objects.parent", RELATION, true), Some(objects.parent.as_str())),
        (want("objects.raw", TEXT, true), Some(objects.raw.as_str())),
        (want("objects.mark", TEXT, true), Some(objects.mark.as_str())),
        (want("objects.href", TEXT, true), Some(objects.href.as_str())),
        (want("objects.deletedAt", DATE, false), objects.deleted_at.as_deref()),
        (want("objects.modified", DATE, false), objects.modified.as_deref()),
    ];
    for key in CardKey::ALL {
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
    let uid = objects.index.get(&CardKey::Uid).map_or("", String::as_str);
    if !has_index(def, [&objects.parent, uid], false) {
        return Some(("index.uid", format!("has no index on ({}, {uid})", objects.parent)));
    }
    let kind = objects.index.get(&CardKey::Kind).map_or("", String::as_str);
    if let Some(FieldType::Enum(variants)) = def.fields.get(kind).map(|field| &field.field_type)
        && let Some(missing) = KINDS.iter().find(|name| !variants.iter().any(|variant| variant == *name))
    {
        return Some(("index.kind", format!("names the enum field {kind}, which has no variant {missing}")));
    }
    None
}

/// The first fault of the three definitions of `entry` (`members` with the members collection, when the entry has one).
fn schema_fault(
    parent: &Collection,
    members: Option<&Collection>,
    objects: &Collection,
    entry: &BookEntryTyped,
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

/// Spec 9.3 and 9.6 for an address-book entry: the versions, the wants of each field, then the index and variant checks.
/// The fault is `<key>: <reason>`.
pub(crate) fn check_book_entry(entry: &BookEntry, reader: &Reader<'_>) -> Result<BookEntryTyped, String> {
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

/// Each want of the entry check (S1: fail closed), each with its twin: the entry of the example passes.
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

    fn books() -> Collection {
        def(
            &[("owner", relation("users")), ("name", FieldType::Text), ("description", FieldType::Text), ("deleted_at", FieldType::Date)],
            &[(&["owner"], false)],
        )
    }

    fn members() -> Collection {
        def(&[("book", relation("contacts/books")), ("user", relation("users"))], &[(&["book", "user"], true), (&["user"], false)])
    }

    fn card_fields() -> Vec<(&'static str, FieldType)> {
        vec![
            ("book", relation("contacts/books")),
            ("vcf", FieldType::Text),
            ("vcf_mark", FieldType::Text),
            ("dav_name", FieldType::Text),
            ("uid", FieldType::Text),
            ("full_name", FieldType::Text),
            ("given_name", FieldType::Text),
            ("family_name", FieldType::Text),
            ("email", FieldType::Text),
            ("phone", FieldType::Text),
            ("org", FieldType::Text),
            ("title", FieldType::Text),
            ("note", FieldType::Text),
            ("kind", FieldType::Enum(vec!["individual".to_string(), "group".to_string()])),
            ("updated", FieldType::Date),
            ("deleted_at", FieldType::Date),
        ]
    }

    const CARD_INDEXES: [(&[&str], bool); 2] = [(&["book", "dav_name"], true), (&["book", "uid"], false)];

    fn cards_with(change: (&'static str, FieldType)) -> Collection {
        let mut fields = card_fields();
        for item in &mut fields {
            if item.0 == change.0 {
                item.1 = change.1.clone();
            }
        }
        def(&fields, &CARD_INDEXES)
    }

    /// The raw entry of `example/packages/contacts/server/index.ts`, with `versions` set to `versions`.
    fn raw_with(versions: Option<Json>) -> BookEntry {
        let mut value = serde_json::json!({
            "name": "contacts", "aliases": ["/contacts"],
            "parent": {
                "collection": "contacts/books", "owner": "owner",
                "members": { "collection": "contacts/members", "parent": "book", "user": "user" },
                "name": "name", "description": "description", "deletedAt": "deleted_at",
            },
            "objects": {
                "collection": "contacts/cards", "parent": "book", "raw": "vcf", "mark": "vcf_mark", "href": "dav_name",
                "deletedAt": "deleted_at", "modified": "updated",
                "index": {
                    "uid": "uid", "fullName": "full_name", "givenName": "given_name", "familyName": "family_name",
                    "email": "email", "phone": "phone", "org": "org", "title": "title", "note": "note", "kind": "kind",
                },
            },
        });
        if let (Some(versions), Some(object)) = (versions, value.as_object_mut()) {
            object.insert("versions".to_string(), versions);
        }
        BookEntry { name: "contacts".to_string(), package: PackageName::parse("contacts").unwrap(), raw: value }
    }

    fn entry() -> BookEntryTyped {
        parse(&raw_with(Some(serde_json::json!(["4.0", "3.0"])))).unwrap()
    }

    fn key_of(fault: Option<(&'static str, String)>) -> Option<&'static str> {
        fault.map(|(key, _)| key)
    }

    #[test]
    fn the_example_entry_passes_and_is_typed() {
        let entry = entry();
        assert_eq!(schema_fault(&books(), Some(&members()), &cards_with(("note", FieldType::Text)), &entry), None);
        assert_eq!(entry.objects.index.len(), 10);
        assert_eq!(entry.objects.index.get(&CardKey::FullName).map(String::as_str), Some("full_name"));
        assert_eq!(entry.versions, [VCardVersion::V4_0, VCardVersion::V3_0]);
        assert_eq!(entry.aliases, ["/contacts"]);
        assert_eq!(entry.parent.members.as_ref().map(|members| members.parent.as_str()), Some("book"));
        let keys: BTreeSet<&str> = CardKey::ALL.iter().map(|key| key.spec_key()).collect();
        assert_eq!(keys.len(), CardKey::ALL.len(), "each spec key once");
    }

    /// `versions`: none is `4.0`; a list of 3.0 and 4.0 passes; an empty list, a value of another version, and one version
    /// two times are faults.
    #[test]
    fn the_versions_are_checked() {
        assert_eq!(parse(&raw_with(None)).map(|entry| entry.versions), Ok(vec![VCardVersion::V4_0]));
        assert_eq!(parse(&raw_with(Some(serde_json::json!(["3.0"])))).map(|entry| entry.versions), Ok(vec![VCardVersion::V3_0]));
        for bad in [serde_json::json!([]), serde_json::json!(["2.1"]), serde_json::json!(["4.0", "4.0"]), serde_json::json!("4.0")] {
            let fault = parse(&raw_with(Some(bad.clone()))).map(|_| ()).unwrap_err();
            assert_eq!(fault.0, "versions", "{bad}: {fault:?}");
        }
    }

    /// Each index key needs its kind: `kind` to an int is the fault of A5.
    #[test]
    fn each_index_column_needs_its_kind() {
        let entry = entry();
        let cases = [
            ("kind", FieldType::Int, "index.kind"),
            ("kind", FieldType::Bool, "index.kind"),
            ("uid", FieldType::Int, "index.uid"),
            ("full_name", FieldType::Date, "index.fullName"),
            ("given_name", FieldType::Int, "index.givenName"),
            ("family_name", FieldType::Bool, "index.familyName"),
            ("email", FieldType::Int, "index.email"),
            ("phone", FieldType::Int, "index.phone"),
            ("org", FieldType::Int, "index.org"),
            ("title", FieldType::Int, "index.title"),
            ("note", FieldType::Int, "index.note"),
            ("vcf", FieldType::Bool, "objects.raw"),
            ("vcf_mark", FieldType::Int, "objects.mark"),
            ("dav_name", FieldType::Bool, "objects.href"),
            ("updated", FieldType::Text, "objects.modified"),
            ("deleted_at", FieldType::Text, "objects.deletedAt"),
            ("book", FieldType::Text, "objects.parent"),
            ("book", relation("users"), "objects.parent"),
        ];
        for (column, field_type, key) in cases {
            assert_eq!(key_of(objects_fault(&cards_with((column, field_type.clone())), &entry)), Some(key), "{column}: {field_type:?}");
        }
        assert_eq!(objects_fault(&cards_with(("kind", FieldType::Text)), &entry), None, "kind may be a text");
    }

    /// `uid` is required; each other key is optional.
    #[test]
    fn a_missing_uid_is_a_fault() {
        let mut entry = entry();
        for key in CardKey::ALL.into_iter().filter(|key| *key != CardKey::Uid) {
            entry.objects.index.remove(&key);
        }
        assert_eq!(objects_fault(&cards_with(("note", FieldType::Text)), &entry), None, "only uid is required");
        entry.objects.index.remove(&CardKey::Uid);
        assert_eq!(key_of(objects_fault(&cards_with(("note", FieldType::Text)), &entry)), Some("index.uid"));
    }

    /// The indexes of spec 9.6: (parent, href) unique, (parent, uid), and the scope column leads an index.
    #[test]
    fn the_indexes_are_checked() {
        let entry = entry();
        let with = |indexes: &[(&[&str], bool)]| def(&card_fields(), indexes);
        assert_eq!(objects_fault(&with(&CARD_INDEXES), &entry), None, "the twin");
        let no_unique = with(&[(&["book", "dav_name"], false), (&["book", "uid"], false)]);
        assert_eq!(key_of(objects_fault(&no_unique, &entry)), Some("objects.href"));
        let no_uid = with(&[(&["book", "dav_name"], true)]);
        assert_eq!(key_of(objects_fault(&no_uid, &entry)), Some("index.uid"));
        let no_scope = with(&[(&["dav_name", "book"], true), (&["uid"], false)]);
        assert_eq!(key_of(objects_fault(&no_scope, &entry)), Some("objects.parent"));
    }

    /// An enum `kind` must have `individual` and `group`; more variants pass.
    #[test]
    fn an_enum_kind_needs_both_variants() {
        let entry = entry();
        let enum_of = |variants: &[&str]| FieldType::Enum(variants.iter().map(|variant| (*variant).to_string()).collect());
        let fault = objects_fault(&cards_with(("kind", enum_of(&["individual"]))), &entry);
        assert!(fault.as_ref().is_some_and(|(key, reason)| *key == "index.kind" && reason.contains("group")), "{fault:?}");
        assert_eq!(objects_fault(&cards_with(("kind", enum_of(&["group", "individual", "org"]))), &entry), None);
    }

    /// The parent and the members columns need their kinds and targets.
    #[test]
    fn the_parent_and_the_members_are_checked() {
        let entry = entry();
        let parent_with = |column: &str, field_type: FieldType| {
            let mut def = books();
            def.fields.insert(column.to_string(), field(field_type));
            def
        };
        let cases = [
            ("owner", FieldType::Text, "parent.owner"),
            ("owner", relation("contacts/books"), "parent.owner"),
            ("name", FieldType::Int, "parent.name"),
            ("description", FieldType::Bool, "parent.description"),
            ("deleted_at", FieldType::Text, "parent.deletedAt"),
        ];
        for (column, field_type, key) in cases {
            assert_eq!(key_of(parent_fault(&parent_with(column, field_type.clone()), &entry)), Some(key), "{column}: {field_type:?}");
        }
        assert_eq!(parent_fault(&books(), &entry), None, "the twin");
        let members_map = entry.parent.members.clone().unwrap();
        assert_eq!(members_fault(&members(), "contacts/books", &members_map), None, "the twin");
        let mut wrong = members();
        wrong.fields.insert("book".to_string(), field(relation("users")));
        assert_eq!(key_of(members_fault(&wrong, "contacts/books", &members_map)), Some("members.parent"));
    }

    /// The probe row has the mapped required columns and `kind`, with the entry's column names.
    #[test]
    fn the_probe_row_has_the_card_columns() {
        let row = entry().probe_row("P");
        let keys: Vec<&str> = row.keys().map(String::as_str).collect();
        assert_eq!(keys, ["book", "dav_name", "kind", "uid", "vcf", "vcf_mark"]);
        assert_eq!(row.get("book"), Some(&Value::Text("P".to_string())));
        assert_eq!(row.get("kind"), Some(&Value::Text("individual".to_string())));
        assert_eq!(row.get("dav_name"), Some(&Value::Text("x.vcf".to_string())));
    }
}
